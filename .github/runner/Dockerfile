FROM ubuntu:24.04

ARG RUNNER_VERSION=2.339.1

ENV DEBIAN_FRONTEND=noninteractive \
    LANG=C.UTF-8 \
    LC_ALL=C.UTF-8

# Remove Ubuntu container dpkg excludes so .deb QA tests extract /usr/share/man and /usr/share/doc
RUN rm -f /etc/dpkg/dpkg.cfg.d/excludes

# Install base tools, GitHub CLI, and all SerialBroker CI/packaging dependencies
RUN apt-get update && apt-get install -y --no-install-recommends \
      ca-certificates \
      curl \
      gnupg \
    && install -m 0755 -d /etc/apt/keyrings \
    && curl -fsSL https://cli.github.com/packages/githubcli-archive-keyring.gpg \
         -o /etc/apt/keyrings/githubcli-archive-keyring.gpg \
    && chmod a+r /etc/apt/keyrings/githubcli-archive-keyring.gpg \
    && echo "deb [arch=$(dpkg --print-architecture) signed-by=/etc/apt/keyrings/githubcli-archive-keyring.gpg] https://cli.github.com/packages stable main" \
         > /etc/apt/sources.list.d/github-cli.list \
    && apt-get update && apt-get install -y --no-install-recommends \
      apt-utils \
      build-essential \
      desktop-file-utils \
      dpkg-dev \
      gh \
      git \
      gzip \
      jq \
      libgl-dev \
      libgtk-3-dev \
      libudev-dev \
      libwayland-dev \
      libx11-dev \
      libxcb-render0-dev \
      libxcb-shape0-dev \
      libxcb-xfixes0-dev \
      libxkbcommon-dev \
      lintian \
      lsb-release \
      musl-tools \
      openssh-client \
      pkg-config \
      sudo \
      tar \
      udev \
      unzip \
      xz-utils \
      zip \
    && rm -rf /var/lib/apt/lists/*

# Create non-root runner user with passwordless sudo (required by workflow apt steps)
# and dialout group membership for optional USB-UART passthrough testing.
RUN useradd -m -s /bin/bash -G sudo,dialout runner \
    && echo "runner ALL=(ALL) NOPASSWD:ALL" > /etc/sudoers.d/runner \
    && chmod 0440 /etc/sudoers.d/runner

# Install GitHub Actions Runner and its official .NET runtime dependencies
WORKDIR /home/runner/actions-runner
RUN curl -fsSL -o actions-runner.tar.gz \
      "https://github.com/actions/runner/releases/download/v${RUNNER_VERSION}/actions-runner-linux-x64-${RUNNER_VERSION}.tar.gz" \
    && tar -xzf actions-runner.tar.gz \
    && rm -f actions-runner.tar.gz \
    && ./bin/installdependencies.sh \
    && rm -rf /var/lib/apt/lists/*

RUN mkdir -p \
      /home/runner/runner-state \
      /home/runner/actions-runner/_work \
      /home/runner/.cargo/registry \
      /home/runner/.cargo/git \
    && chown -R runner:runner /home/runner

COPY entrypoint.sh /usr/local/bin/entrypoint.sh
RUN chmod 0755 /usr/local/bin/entrypoint.sh

USER runner

ENV CARGO_HOME=/home/runner/.cargo \
    RUSTUP_HOME=/home/runner/.rustup \
    PATH=/home/runner/.cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin

# Pre-install stable Rust toolchain with clippy, rustfmt, and static musl target
RUN curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y \
      --default-toolchain stable \
      --profile default \
      --component rustfmt,clippy \
      --target x86_64-unknown-linux-musl \
    && rustc --version \
    && cargo --version

ENTRYPOINT ["/usr/local/bin/entrypoint.sh"]
