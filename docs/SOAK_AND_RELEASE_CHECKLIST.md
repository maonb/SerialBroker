# 72-Hour Soak & Open-Source Release Verification Checklist (Gate 4)

Use this checklist before cutting a `v1.0.0` GitHub release tag.

## 1. 72-Hour Continuous Soak & Memory Profile

Run the bounded soak harness for 72 hours (`259200` seconds) in release mode:

```bash
SERIALBROKER_SOAK_SECS=259200 cargo test --release -p broker-core --test gate3_hil_soak gate3_bounded_soak_flat_profile -- --nocapture
```

Optional heap/leak profiling on Linux (`valgrind` / `heaptrack`):

```bash
cargo build --release -p broker-cli
valgrind --leak-check=full ./target/release/broker-cli up --port mock0 --baud 115200 --mock
```

Expected result:
- `dropped_rx_events == 0`, `dropped_tx_requests == 0`
- Flat RSS / zero memory growth across 72 hours (`idle RAM < 20 MB`)
- `target/release/broker-cli` binary `< 5 MB`

## 2. Clean VM Install / Uninstall Matrix

| OS | Artifact | Install Check | Clean Uninstall Check |
| --- | --- | --- | --- |
| **Ubuntu (clean VM)** | `serialbroker_<ver>_amd64.deb` | `sudo dpkg -i serialbroker_*.deb && broker-cli doctor` | `sudo apt-get purge -y serialbroker` (0 leftover files in `/usr/bin` or `/lib/udev/rules.d`) |
| **Ubuntu (static)** | `serialbroker-cli-<tag>-x86_64-linux-musl.tar.gz` | Extract, run `./broker-cli up --mock` | Remove binary + `~/.cache/serialbroker` |
| **macOS (clean VM)** | `serialbroker-<ver>-macos-universal.tar.gz` | Verify `lipo -info` shows `x86_64` + `arm64`; verify Gatekeeper / notarization (or OSS quarantine note if unsigned) | Remove extracted binaries + `~/Library/Caches` / `~/.cache/serialbroker` |
| **Windows (clean VM)** | `serialbroker-<ver>-x64.msi` / `.zip` | Install `.msi`, open new terminal, run `broker-cli doctor` | Uninstall via **Apps & Features** / `msiexec /x` (verify `PATH` & `Program Files\SerialBroker` removed) |

## 3. GitHub Release Steps

1. Verify `./.agents/skills/serialbroker-team/scripts/gate_check.sh --static-only` and `cargo test --workspace` pass on `main`.
2. Update `CHANGELOG.md` and `Cargo.toml` version.
3. Tag and push (`git tag -a v0.1.0 -m "Release v0.1.0" && git push origin v0.1.0`).
4. Confirm `.github/workflows/release.yml` publishes all artifacts, `SHA256SUMS.txt`, and GitHub SLSA build provenance attestations.
