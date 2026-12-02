# Windows desktop build measurements

The starting point is `7d4bfd365c8d40ad1e8de72d0ab74329a76e7e4b` on `feat/desktop-polish`. The Windows host has 16 logical processors, 16 GiB of RAM, Rust 1.100.1 for `x86_64-pc-windows-msvc`, and the installed OpenSSL Win64 SDK. Each run used the default encrypted-catalog feature, the checked-in lockfile, two Cargo jobs, and an empty target directory on D:. The Rust toolchain and Cargo registry were already installed. The cache-only measurements use `4a550452`. The profile measurements use `08c2ae67` and the later documentation and CI changes.

| Configuration | Command | Wall time | Initial host commit | Peak host commit | Target files |
| --- | --- | ---: | ---: | ---: | ---: |
| Baseline, MSVC linker | `cargo test --locked` | 13m 33s | 26.03 GiB | 38.91 GiB | 5.05 GiB |
| sccache only, first worktree | `cargo test --locked` | 6m 24s | 26.46 GiB | 36.94 GiB | 5.06 GiB |
| sccache only, second worktree | `cargo test --locked` | 4m 16s | 26.44 GiB | 32.84 GiB | 5.06 GiB |
| Lightweight debug info and `rust-lld`, cold sccache | `cargo test --locked` | 6m 40s | 26.69 GiB | 35.26 GiB | 3.04 GiB |
| Lightweight debug info and `rust-lld`, second worktree | `cargo test --locked` | 3m 48s | 26.65 GiB | 32.04 GiB | 3.04 GiB |
| Baseline, MSVC linker | `cargo build --locked --release -p khitmee-desktop` | 15m 56s | 33.59 GiB | 35.82 GiB | 2.07 GiB |
| sccache only | `cargo build --locked --release -p khitmee-desktop` | 12m 00s | 25.51 GiB | 27.31 GiB | 2.07 GiB |
| sccache and `rust-lld`, fat LTO | `cargo build --locked --release -p khitmee-desktop` | 10m 11s | 21.87 GiB | 25.64 GiB | 2.07 GiB |
| `rust-lld` and `verify` | `cargo build --locked --profile verify -p khitmee-desktop` | 8m 33s | 27.32 GiB | 30.59 GiB | 2.68 GiB |

Wall time covers the MSVC wrapper, compilation, linking and test execution when applicable. Peak commit is the highest system-wide committed-memory sample at 250 ms intervals. Other worktrees were active during the benchmarks, so peak host commit includes those processes. Target sizes are the summed logical file sizes after Cargo exits. The shared cache is measured separately from each checkout’s target. Warm-cache runs start in a second checkout with an empty target, reusing the shared sccache populated by the preceding run.

The baseline ran 217 tests. Cargo reported under one second of test execution across the suites, so this change keeps the existing test runner.

Each second worktree reused 417 compiler results with 38 misses (91.65% of cache lookups). The optimized test pair occupied 0.48 GiB in the shared cache. The cache occupied 1.15 GiB after the cache-only pair also completed.

The clean `verify` build produced a 32.20 MiB executable and retained incremental state in its target. Its target occupied 2.68 GiB, compared with 2.07 GiB for the original fat-LTO target. The shared cache occupied 1.60 GiB after `verify` and 2.00 GiB after the final release build.

## Build paths

- The workspace still owns its Cargo outputs. sccache reuses cacheable compiler outputs across checkouts and is capped at 2 GiB by default. Cargo still runs build scripts, links binaries and procedural macros, and keeps incremental workspace state in the checkout. [sccache Rust support](https://github.com/mozilla/sccache/blob/v0.20.1/docs/Rust.md)
- Local live testing uses `--profile verify`. Use `cargo-release` for local verify and release benchmarks to serialize release-type builds on the VM. The fat-LTO profile is reserved for packaging.
- The locked default Windows build links OpenSSL and enables Slint's software and FemtoVG renderers. The optional native Skia renderer was outside the measured feature set.
- GitHub Actions builds the Windows `verify` artifact for desktop PRs and the `release` artifact for desktop changes pushed to `feat/desktop-polish`. The artifact includes the executable and its OpenSSL and Visual C++ runtime DLLs. [`desktop-build.yml`](../../.github/workflows/desktop-build.yml)
- The cleanup command reports the sizes of desktop targets from worktrees whose branch is an ancestor of `origin/main` or `origin/feat/desktop-polish`, or whose configured upstream branch is absent on `origin`. Deletion checks the worktree and current desktop processes again just before removing a target. Run it during a quiet build window. [`clean_stale_targets.ps1`](../tools/clean_stale_targets.ps1)

The host dry run listed 20 targets with 158.77 GiB of logical files. A disposable test repository verified deletion of merged and deleted-upstream targets and preservation of running, locked and junction-containing targets. The host dry run left its worktrees intact.

The Windows verify job built and staged the executable in 3m 04s after the integration branch started staging runtime DLLs from the executable's imports. The job reported 526 cache hits and 3 misses (99.43% of cache lookups). The archive was 16.54 MiB, or 39.37 MiB unpacked. The PR downloader verified the executable, `libcrypto-3-x64.dll` and `vcruntime140.dll`. Peak runner commit is unavailable. [Windows verify run](https://github.com/Morris-Zin/Embryo/actions/runs/46908581570)
