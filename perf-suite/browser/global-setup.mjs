import fs from "node:fs/promises";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { request } from "@playwright/test";
import { DEFAULT_BASE_URL, loginRequest, readEnvFile } from "./lib/counter_bench.mjs";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
export const storageStatePath = path.resolve(__dirname, "../results/browser/live-storage-state.json");

async function writeStorageState(state) {
  await fs.mkdir(path.dirname(storageStatePath), { recursive: true });
  await fs.writeFile(storageStatePath, JSON.stringify(state), "utf8");
}

export default async function globalSetup() {
  const empty = { cookies: [], origins: [] };
  if (process.env.BENCH_FIXTURE === "1") {
    await writeStorageState(empty);
    return;
  }
  const repoRoot = path.resolve(__dirname, "../..");
  const envFile = readEnvFile(path.join(repoRoot, "perf-suite/docker/.env"));
  const password = process.env.BENCH_ADMIN_PASSWORD || process.env.ADMIN_PASSWORD || envFile.ADMIN_PASSWORD;
  if (!password) {
    await writeStorageState(empty);
    return;
  }
  const baseUrl = process.env.BENCH_URL || DEFAULT_BASE_URL;
  const user = process.env.BENCH_ADMIN_USER || "Administrator";
  const context = await request.newContext({ baseURL: baseUrl });
  try {
    await loginRequest(context, baseUrl, user, password);
    await writeStorageState(await context.storageState());
  } finally {
    await context.dispose();
  }
}
