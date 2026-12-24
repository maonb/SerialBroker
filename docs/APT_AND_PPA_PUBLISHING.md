# Publishing SerialBroker to APT, Ubuntu PPA, and Debian/Ubuntu Universe

This guide covers all three levels of Ubuntu/Debian APT distribution supported by this repository.

---

## Level 1: Self-Hosted GPG-Signed APT Repository (GitHub Pages — Ready Now)

The workflow [`.github/workflows/release-apt.yml`](../.github/workflows/release-apt.yml) automatically builds `amd64` and `arm64` `.deb` packages, validates them with `lintian`, publishes a GitHub Release, and deploys a signed APT repository to `https://maonb.github.io/SerialBroker`.

### One-Time Setup (2 minutes)

1. **Generate a dedicated GPG signing key** (no passphrase or with passphrase):
   ```bash
   gpg --batch --passphrase '' --quick-generate-key \
     "SerialBroker APT Signing Key <nguyenbamao1999@gmail.com>" rsa4096 sign 5y
   ```
2. **Export the private key**:
   ```bash
   gpg --list-secret-keys --keyid-format LONG nguyenbamao1999@gmail.com
   gpg --armor --export-secret-keys <KEY_ID>
   ```
3. **Add GitHub Repository Secrets** (`Settings → Secrets and variables → Actions`):
   - `APT_GPG_PRIVATE_KEY`: paste the full ASCII-armored private key block (`-----BEGIN PGP PRIVATE KEY BLOCK----- ...`).
   - `APT_GPG_PASSPHRASE` *(optional)*: only needed if you set a passphrase.
4. **Enable GitHub Pages** (`Settings → Pages`):
   - Set **Source** to **GitHub Actions**.
5. **Trigger a release**:
   ```bash
   git tag -a v0.1.7 -m "Release v0.1.7"
   git push origin v0.1.7
   ```

Users can then install and update via `apt`:

```bash
curl -fsSL https://maonb.github.io/SerialBroker/serialbroker.gpg \
  | sudo tee /usr/share/keyrings/serialbroker.gpg >/dev/null

cat <<'EOF' | sudo tee /etc/apt/sources.list.d/serialbroker.sources >/dev/null
Types: deb
URIs: https://maonb.github.io/SerialBroker
Suites: stable
Components: main
Signed-By: /usr/share/keyrings/serialbroker.gpg
EOF

sudo apt-get update
sudo apt-get install -y serialbroker
```

---

## Level 2: Launchpad PPA (`sudo add-apt-repository ppa:maonb/serialbroker`)

Launchpad buildds run completely offline and require a Debian source package (`.dsc`, `.orig.tar.xz`, `.debian.tar.xz`, `_source.changes`).

1. Create a PPA named `serialbroker` on [Launchpad](https://launchpad.net/) and register your GPG public key there.
2. Build the vendored Debian source package locally:
   ```bash
   ./packaging/linux/build-source-deb.sh --series noble
   ```
3. Upload to Launchpad:
   ```bash
   dput ppa:maonb/serialbroker dist/ppa/serialbroker_*_source.changes
   ```

The `debian/` directory splits the build into two Debian-policy-compliant binary packages:
- `serialbroker`: headless CLI (`serialbroker`), TUI (`serialbroker-tui`), manpages, and `/usr/lib/udev/rules.d/70-serialbroker.rules`.
- `serialbroker-gui`: desktop GUI (`serialbroker-gui`), `.desktop` launcher, icon, and manpage.

---

## Level 3: Official Ubuntu `Universe` (via Debian `unstable/sid`)

Ubuntu syncs new community packages from Debian `unstable`. Debian Policy forbids vendoring Rust crates during package builds — every dependency must already exist as a `librust-*-dev` package in Debian.

Because `broker-gui` (`eframe`/`egui`) pulls a large dependency tree, the recommended path is:
1. Publish `broker-core` and `broker-cli` (renamed/aliased as `serialbroker`) to `crates.io`.
2. Open an **ITP (Intent To Package)** bug on Debian BTS (`reportbug wnpp`) for the headless `serialbroker` package.
3. Package via the **Debian Rust Team** (`debcargo` on `salsa.debian.org/rust-team/debcargo-conf`) where core dependencies (`tokio`, `clap`, `serde`, `bytes`, `libc`, `tracing`) are already packaged.
4. Once `serialbroker` enters Debian `testing`, Ubuntu automatically imports it into `universe` for the next Ubuntu release cycle.
