# SerialBroker Dockerized GitHub Actions Runner

Self-hosted Linux `x86_64` GitHub Actions runner container (`ubuntu:24.04`) pre-configured for `maonb/SerialBroker`.

## Pre-installed Toolchain

- **GitHub Actions Runner** (`v2.339.1`, auto-persisted credentials across container restarts/rebuilds)
- **Rust stable** (`rustup`, `cargo`, `clippy`, `rustfmt`, plus `x86_64-unknown-linux-musl` target)
- **Linux GUI & Serial headers** (`libudev-dev`, `libgtk-3-dev`, `libx11-dev`, `libxcb-*-dev`, `libxkbcommon-dev`, `libgl-dev`, `libwayland-dev`)
- **Debian & APT packaging tools** (`dpkg-dev`, `apt-utils`, `lintian`, `desktop-file-utils`, `musl-tools`, `gnupg`, `gh`)

## Quick Start

1. Copy `.env.example` to `.env`:
   ```bash
   cd .github/runner
   cp .env.example .env
   ```

2. Open **Settings → Actions → Runners → New self-hosted runner**:
   https://github.com/maonb/SerialBroker/settings/actions/runners/new?arch=x64&os=linux

3. Copy the registration token (the `--token AAAA...` value) into `.github/runner/.env`:
   ```dotenv
   RUNNER_TOKEN=YOUR_REGISTRATION_TOKEN
   ```
   *(Alternatively, set `GITHUB_PAT` to a fine-grained PAT with **Administration: Read and write** permission on `maonb/SerialBroker`.)*

4. Build and start the background runner container:
   ```bash
   docker compose up -d --build
   docker compose logs -f
   ```

## Common Operations

- **Check runner status & logs**:
  ```bash
  docker compose -f .github/runner/docker-compose.yml ps
  docker compose -f .github/runner/docker-compose.yml logs --tail=50
  ```
- **Rebuild image (keeps existing registration)**:
  ```bash
  docker compose -f .github/runner/docker-compose.yml up -d --build
  ```
- **Force re-registration with a new token**:
  ```bash
  FORCE_RECONFIGURE=true docker compose -f .github/runner/docker-compose.yml up -d
  ```
- **Public repo security recommendation**:
  In **Settings → Actions → General → Fork pull request workflows from outside collaborators**, keep **Require approval for all external contributors** enabled. In addition, `.github/workflows/ci.yml` automatically routes external fork pull requests to GitHub-hosted `ubuntu-24.04` VMs rather than the self-hosted runner.
