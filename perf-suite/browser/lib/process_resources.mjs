import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const roleProbe = fileURLToPath(new URL("../../lab/diagnostics/process_role_resources.py", import.meta.url));

function runProbe(args) {
  return JSON.parse(execFileSync("python3", ["-B", roleProbe, ...args], {
    encoding: "utf8",
    maxBuffer: 8 * 1024 * 1024,
  }));
}

function proportionalMemory(snapshot) {
  const { members, memory } = snapshot.roles.chromium;
  if (!Number.isFinite(memory.Pss.kib) || memory.Pss.covered !== members.length) {
    throw new Error("Chromium process measurement did not cover every process");
  }
  return memory.Pss.kib;
}

export async function createBrowserProcessProbe(browser) {
  if (process.platform !== "linux") throw new Error("--process-resources requires Linux");
  const session = await browser.newBrowserCDPSession();
  let pid;
  try {
    const { processInfo } = await session.send("SystemInfo.getProcessInfo");
    pid = processInfo.find((process) => process.type === "browser")?.id;
  } finally {
    await session.detach();
  }
  if (!Number.isSafeInteger(pid) || pid <= 1) throw new Error("Chromium did not expose its browser PID");
  const { roles: { runner } } = runProbe(["capture", "--root", `runner=${process.pid}`]);
  const identity = runner.members.find((member) => member.startsWith(`${pid}:`));
  if (!identity || identity === runner.root ||
      fs.readlinkSync(`/proc/${pid}/ns/pid`) !== fs.readlinkSync("/proc/self/ns/pid")) {
    throw new Error("Chromium PID did not belong to this benchmark and Linux PID namespace");
  }
  const browserArgs = fs.readFileSync(`/proc/${pid}/cmdline`, "utf8").split("\0");
  if (!browserArgs.includes("--remote-debugging-pipe") || browserArgs.some((arg) => arg.startsWith("--type="))) {
    throw new Error("Chromium PID did not identify the launched browser process");
  }
  const accountingSha256 = createHash("sha256").update(fs.readFileSync(roleProbe)).digest("hex");

  function capture() {
    const snapshot = runProbe(["capture", "--pss", "--root", `chromium=${pid}`]);
    if (snapshot.roles.chromium.root !== identity) throw new Error("Chromium process changed during the benchmark");
    return { snapshot, pssKiB: proportionalMemory(snapshot) };
  }

  function summarize(start, cycles, postGc) {
    const end = cycles.at(-1).afterClear;
    const directory = fs.mkdtempSync(path.join(os.tmpdir(), "counter-process-"));
    try {
      const beforePath = path.join(directory, "before.json");
      const afterPath = path.join(directory, "after.json");
      fs.writeFileSync(beforePath, JSON.stringify(start.snapshot), { mode: 0o600 });
      fs.writeFileSync(afterPath, JSON.stringify(end.snapshot), { mode: 0o600 });
      const { roles: { chromium } } = runProbe(["compare", beforePath, afterPath]);
      const samples = cycles.map(({ cycle, full, afterClear }) => ({
        cycle, fullPssKiB: full.pssKiB, clearedPssKiB: afterClear.pssKiB,
      }));
      return {
        cpuSeconds: chromium.total_cpu_seconds,
        userCpuSeconds: chromium.user_cpu_seconds,
        systemCpuSeconds: chromium.system_cpu_seconds,
        startPssKiB: start.pssKiB,
        maxSampledPssKiB: Math.max(start.pssKiB, postGc.pssKiB,
          ...samples.flatMap((row) => [row.fullPssKiB, row.clearedPssKiB])),
        postGcPssKiB: postGc.pssKiB,
        samples,
      };
    } finally {
      fs.rmSync(directory, { recursive: true, force: true });
    }
  }
  return { accountingSha256, capture, summarize };
}
