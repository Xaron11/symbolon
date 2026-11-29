# 0003. Android agent: static musl binary

- **Status:** Accepted; decision 3 superseded by [0018](0018-phone-hashing-threads.md)
- **Date:** 2026-11-24
- **Updated:** 2026-11-29: decision first, the spike and M5 measurements moved to [Evidence](#evidence)

## Context

Spec §6 prefers pushing a static `aarch64-unknown-linux-musl` scanner over ADB and running it via `adb exec-out`, with a switch to `aarch64-linux-android` (NDK) if musl misbehaves on real devices, and a `find` + `sha256sum` fallback. The scanner must work across devices, not only the test phone (for example Pixel 10 with Tensor G5 and optional 16 KiB pages).

Before M5, a throwaway agent (BLAKE3 with NEON, `rayon`, `mimalloc`, `release-agent` profile, 845 KB stripped, built with `cargo-zigbuild` per ADR-0002) was run on a Galaxy A54 to check that a musl binary works on Android at all. Its results and those of the M5 scanner are under [Evidence](#evidence). Nothing specific to musl came up: no NDK needed, no user or DNS lookups involved, `/proc` access fine, and SELinux allows exec from `/data/local/tmp` for the shell domain.

## Decision

1. **Keep the static musl agent** (`aarch64-unknown-linux-musl`, built with zig) as the primary Android path. No NDK.
2. **Portability requirements** for every agent build, checked by `just check-agent` in CI and the release workflow:
   - fully static, no `PT_INTERP`;
   - `LOAD` segment alignment ≥ 16 KiB (currently 64 KiB), so it runs on 16 KiB-page kernels (Pixel 8 and later in 16 KB mode, future devices);
   - baseline `aarch64` only (NEON is baseline); no CPU feature assumptions beyond ARMv8.0.
3. ~~**I/O parallelism on Android defaults to 2 hashing threads.**~~ Superseded by [ADR-0018](0018-phone-hashing-threads.md): four threads, overridable.
4. **The `sha256sum` fallback must not trust toybox's exit status.** It hashes each file as `cat -- "$f" | sha256sum` with `set -o pipefail` (mksh supports it; verified to report the EIO), or an equivalent that detects short reads. A file whose read fails is a warning, never a hash.
5. The agent walks `/sdcard` (FUSE). `/data/media/0` is not readable by the shell user. Paths under `Android/data` and `Android/obb` may be denied per package and are reported as warnings.

## Consequences

- Spec §5.4 is confirmed in practice: per-file errors exist on real phones (failing flash or FUSE), so warnings per entry are required, not optional.
- The fallback is 4 to 25 times slower than the agent: it starts processes per file and hashes SHA-256 in toybox, so it suits small folders or phones the agent cannot run on.
- The zig linker's `ignoring deprecated linker optimization setting "1"` message is silenced with `-A linker_messages` in `just build-agent`.
- Still not verified: a kernel in 16 KiB page mode (the release workflow checks the segment alignment instead), MTE-enabled builds, Android 10 or older, and a phone where `/data/local/tmp` is `noexec`. `just android-probe` checks a new device; if exec from `/data/local/tmp` is blocked, the fallback applies.
- The agent pattern (push a static binary, stream an index, remove it afterwards) is meant to carry over to other devices that can run it, such as hosts reached over SSH ([ADR-0027](0027-project-direction.md)).

## Evidence

### Spike on a Galaxy A54 (SM-A546B), 2026-11-24

Device: Android 16 (SDK 36), kernel 5.15 (android13 GKI), 8 cores, 4 KiB pages, SELinux enforcing, toybox 0.8.12. `/sdcard` is FUSE (`/storage/emulated`, `noexec`).

| Check                                                                   | Result                                                                                                                 |
| ----------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------- |
| Push to `/data/local/tmp`, `chmod 755`, exec                            | Works. Runs as `uid=2000(shell)`, context `u:r:shell:s0`.                                                              |
| `/proc/self/status`, `/proc/self/attr/current`, `available_parallelism` | Readable; parallelism = 8.                                                                                             |
| `adb exec-out` NDJSON stream                                            | Clean, no line-ending mangling.                                                                                        |
| Walk `/sdcard` (27,567 files, 5,489 dirs, 17.6 GB)                      | 16.5 s cold, 3.9 s warm. One `EACCES` under `Android/data/<pkg>/…`.                                                    |
| Hash `/sdcard/DCIM` (1,084 files, 2.6 GB), BLAKE3                       | 1 thread 176 MiB/s, **2 threads 238 MiB/s**, 4 threads 227 MiB/s, 8 threads 213 MiB/s.                                 |
| Same tree, `find -print0 \| xargs -0 sha256sum`                         | ≈13.6 s (≈190 MiB/s); `xargs -P 2` ≈12.6 s.                                                                            |
| Unreadable file (EIO at ≈119 MB of a 143 MB video)                      | Agent: per-file `warning`, scan continues. **toybox `sha256sum`: prints a hash of the truncated content and exits 0.** |
| Cleanup                                                                 | Binary removed after the run (`trap … rm`).                                                                            |

### M5 scanner on real phones, 2026-11-25

The M5 scanner (`AdbSource`, the agent built on core, the toybox fallback) was run through the CLI on both phones over USB. Every scan only read the phone, and nothing was left in `/data/local/tmp` afterwards.

**Pixel 10:** Android 17 (SDK 37), Tensor G5, 8 cores, kernel 6.6 with 4 KiB pages, SELinux enforcing, toybox 0.8.13. `/sdcard` is FUSE (`noexec`) over f2fs. The agent runs from `/data/local/tmp` as `uid=2000(shell)`, context `u:r:shell:s0`, as on the A54.

| Check                                             | Galaxy A54                | Pixel 10                                           |
| ------------------------------------------------- | ------------------------- | -------------------------------------------------- |
| `DCIM` with the agent, BLAKE3, 2 threads          | 2.4 GiB in 13.7 s         | 25.6 GiB in 48 s                                   |
| `DCIM` with the agent, SHA-256, 2 threads         | 2.4 GiB in 12.6 s         | 25.6 GiB in 47 s                                   |
| `DCIM` with the fallback, SHA-256                 | 55 s (≈ 45 MiB/s)         | 1,189 s (≈ 22 MiB/s)                               |
| Fallback digests against the agent's              | identical, 1,086 files    | identical, 11,728 files                            |
| Rescan, unchanged                                 | 1.1 s, all digests reused | —                                                  |
| Unreadable files                                  | 2 videos (EIO): warnings  | 4 `EACCES` under `Android/data`: warnings          |
| Files changed while hashed                        | —                         | 3 under `Android/data`: warnings, digest discarded |
| Whole `/sdcard` with the agent, BLAKE3, 2 threads | —                         | 17,183 files, 32.4 GiB hashed in 80.5 s            |
| Whole `/sdcard` with the agent, BLAKE3, 4 threads | —                         | 17,183 files, 32.4 GiB hashed in 51.6 s            |

The thread count was measured again on the Pixel; the result is [ADR-0018](0018-phone-hashing-threads.md). Throughput against the milestone target is summarized in [Benchmarks](../benchmarks.md#phones-over-adb-m5-2026-11-25).
