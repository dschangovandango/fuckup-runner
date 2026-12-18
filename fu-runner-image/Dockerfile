# Prebuilt audit toolchain image.
#
# This image contains the toolchains, not the FUCKUP source. The audit
# workflow mounts the per-job runner bundle at /opt/runner and sets
# PYTHONPATH=/opt/runner, so pipeline changes do not require an image rebuild.
FROM ubuntu:24.04

ENV DEBIAN_FRONTEND=noninteractive
ENV PYTHONUNBUFFERED=1
ENV PIP_DISABLE_PIP_VERSION_CHECK=1
ENV PATH=/root/.foundry/bin:/root/.local/bin:/usr/local/go/bin:/usr/local/bin:$PATH

RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates curl wget git jq unzip xz-utils tar gnupg lsb-release \
    build-essential cmake ninja-build pkg-config libdbus-1-dev clang llvm libclang-dev \
    libssl-dev libffi-dev libgmp-dev libxml2-dev libxslt1-dev libpq-dev \
    python3 python3-pip python3-venv python3-dev \
    golang-go \
    nmap openssl dnsutils netcat-openbsd socat lsof procps \
    ripgrep fd-find vim less poppler-utils \
    && rm -rf /var/lib/apt/lists/*

# Node 24 + pnpm/yarn. Ubuntu's nodejs is too old for several Solidity/JS repos.
RUN curl -fsSL https://deb.nodesource.com/setup_24.x | bash - && \
    apt-get install -y --no-install-recommends nodejs && \
    corepack enable && \
    corepack prepare pnpm@latest --activate && \
    corepack prepare yarn@stable --activate && \
    node --version && npm --version && pnpm --version && yarn --version

# Rust stable (cargo, rustc, rustfmt, clippy).
RUN curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs -o /tmp/rustup.sh && \
    sh /tmp/rustup.sh -y --default-toolchain stable --profile default && \
    /root/.cargo/bin/rustc --version && /root/.cargo/bin/cargo --version

# Substrate/Rust CCIM syn-harvester, built once and baked in. The guest's
# deterministic surface harvester (python -m agent.harvest) calls this binary
# for Rust/Anchor/ICP parts via FUCKUP_HARVESTER_BIN, so no per-run cargo build
# of the harvester (that would re-invite the ENOSPC we just fixed).
COPY fu-runner-image/substrate_ccim_harvester /opt/substrate_ccim_harvester
RUN cd /opt/substrate_ccim_harvester && \
    /root/.cargo/bin/cargo build --release --locked && \
    test -x target/release/harvester && \
    ./target/release/harvester --help >/dev/null 2>&1 || true
ENV FUCKUP_HARVESTER_BIN=/opt/substrate_ccim_harvester/target/release/harvester

# Foundry (forge, cast, anvil, chisel).
RUN curl -fsSL https://foundry.paradigm.xyz | bash && \
    /root/.foundry/bin/foundryup && \
    /root/.foundry/bin/forge --version

# Heimdall (Jon-Becker/heimdall-rs): decompile the deployed runtime bytecode
# of an UNVERIFIED address into readable Solidity + a recovered ABI, so the
# campaign prepare ledger and the auditor have a real surface instead of a
# bare bytecode address. Installed via bifrost (prebuilt binary; the Rust
# toolchain above is bifrost's build fallback when no prebuilt matches).
RUN PATH="/root/.cargo/bin:$PATH" && \
    curl -L https://raw.githubusercontent.com/Jon-Becker/heimdall-rs/main/bifrost/install | bash && \
    PATH="/root/.cargo/bin:$PATH" /root/.bifrost/bin/bifrost && \
    ln -sf /root/.bifrost/bin/heimdall /usr/local/bin/heimdall && \
    heimdall --version

# Sui / Move.
RUN curl -fsSL https://raw.githubusercontent.com/MystenLabs/suiup/main/install.sh | bash && \
    for i in 1 2 3; do \
        /root/.local/bin/suiup install sui@1.84.0 && break; \
        echo "suiup install attempt $i failed; retrying" >&2; \
        sleep 10; \
    done && \
    /root/.local/bin/sui --version

# The rewrite's guest (agent/ + contracts/, fetched per job) is pinned to
# the host's versions: its contracts must validate exactly as on the host.
RUN python3 -m pip install --break-system-packages --no-cache-dir \
    pydantic==2.13.4 httpx==0.28.1 openai==2.44.0

# Python audit stack: runner client, EVM tooling, fuzzers, Vyper, Halmos.
RUN python3 -m pip install --break-system-packages --no-cache-dir \
    requests python-json-logger \
    web3 eth-utils eth-abi eth-account eth-typing evmole \
    py-solc-x solc-select slither-analyzer crytic-compile \
    vyper halmos \
    beautifulsoup4 lxml html5lib numpy scipy \
    opentelemetry-api opentelemetry-sdk \
    opentelemetry-exporter-otlp-proto-grpc && \
    solc-select install 0.8.28 && solc-select use 0.8.28 && \
    solc --version && slither --version

# EVM fuzzers used by the audit toolset, pinned: their "latest" asset names
# change between releases.
RUN mkdir -p /opt/fuzz /usr/local/bin && \
    curl -fsSL -o /tmp/echidna.tar.gz \
      https://github.com/crytic/echidna/releases/download/v2.4.0/echidna-2.4.0-x86_64-linux.tar.gz && \
    tar -xzf /tmp/echidna.tar.gz -C /opt/fuzz && \
    chmod +x /opt/fuzz/echidna && ln -sf /opt/fuzz/echidna /usr/local/bin/echidna && \
    curl -fsSL -o /tmp/medusa.tar.gz \
      https://github.com/crytic/medusa/releases/download/v1.5.1/medusa-linux-x64.tar.gz && \
    tar -xzf /tmp/medusa.tar.gz -C /opt/fuzz && \
    chmod +x /opt/fuzz/medusa && ln -sf /opt/fuzz/medusa /usr/local/bin/medusa && \
    echidna --version && medusa --version

# Cairo / Starknet: Scarb, Starknet Foundry, Clarinet.
# Clarinet renamed its release assets: the old `clarinet-linux-x64.tar.gz`
# 404s, the real ones are `clarinet-linux-x64-glibc.tar.gz` / `-musl`.
RUN curl --proto '=https' --tlsv1.2 -sSf \
      https://docs.swmansion.com/scarb/install.sh | sh && \
    curl -sL https://raw.githubusercontent.com/foundry-rs/starknet-foundry/master/scripts/install.sh | sh && \
    curl -fsSL -o /tmp/clarinet.tar.gz \
      https://github.com/hirosystems/clarinet/releases/latest/download/clarinet-linux-x64-glibc.tar.gz && \
    tar -xzf /tmp/clarinet.tar.gz -C /usr/local/bin && \
    chmod +x /usr/local/bin/clarinet && clarinet --version

# Aptos CLI, iota, gaiad and wasmd, pinned to releases that ship Linux
# binaries: their "latest" releases have moved (aptos-core's latest is a node
# release, iota ships .tgz, wasmd's latest has no binaries).
RUN set -eux; \
    curl -fsSL -o /tmp/aptos.zip \
      https://github.com/aptos-labs/aptos-core/releases/download/aptos-cli-v9.6.0/aptos-cli-9.6.0-Ubuntu-24.04-x86_64.zip; \
    unzip -q /tmp/aptos.zip -d /usr/local/bin; \
    chmod +x /usr/local/bin/aptos; \
    /usr/local/bin/aptos --version

RUN set -eux; \
    mkdir -p /tmp/iota; \
    curl -fsSL -o /tmp/iota.tgz \
      https://github.com/iotaledger/iota/releases/download/v1.37.0/iota-v1.37.0-linux-x86_64.tgz; \
    tar -xzf /tmp/iota.tgz -C /tmp/iota; \
    install -m 755 "$(find /tmp/iota -type f -name iota | head -1)" /usr/local/bin/iota; \
    rm -rf /tmp/iota /tmp/iota.tgz; \
    iota --version

RUN set -eux; \
    curl -fsSL -o /usr/local/bin/gaiad \
      https://github.com/cosmos/gaia/releases/download/v29.2.1/gaiad-v29.2.1-linux-amd64; \
    chmod +x /usr/local/bin/gaiad; \
    mkdir -p /tmp/wasmd; \
    curl -fsSL -o /tmp/wasmd.tar.gz \
      https://github.com/CosmWasm/wasmd/releases/download/v0.51.0/wasmd-v0.51.0-linux-amd64.tar.gz; \
    tar -xzf /tmp/wasmd.tar.gz -C /tmp/wasmd; \
    install -m 755 "$(find /tmp/wasmd -type f -name wasmd | head -1)" /usr/local/bin/wasmd; \
    find /tmp/wasmd -name 'libwasmvm*.so' -exec install -m 644 {} /usr/local/lib/ \; ; \
    ldconfig; \
    rm -rf /tmp/wasmd /tmp/wasmd.tar.gz; \
    gaiad version --long | head -1; wasmd version

# Solana / Agave toolchain (solana, cargo-build-sbf, solana-test-validator).
RUN sh -c "$(curl -sSfL https://release.anza.xyz/stable/install)" && \
    /root/.local/share/solana/install/active_release/bin/solana --version

# Motoko (Internet Computer): the moc compiler (prebuilt) to compile/type-check
# .mo sources, and dfx (best-effort) for canister project builds. Building moc
# from source needs OCaml+dune+nix and is out of scope.
RUN set -eux; \
    url=$(curl -fsSL https://api.github.com/repos/dfinity/motoko/releases/latest \
          | grep -oE 'https://[^"]*motoko-Linux-x86_64-[^"]*\.tar\.gz' | head -1); \
    (curl -fsSL -o /tmp/moc.tar.gz "$url" \
       && tar -xzf /tmp/moc.tar.gz -C /usr/local/bin \
       && chmod +x /usr/local/bin/moc && moc --version) || echo "moc unavailable"; \
    rm -f /tmp/moc.tar.gz; \
    (DFXVM_INIT_YES=1 sh -ci "$(curl -fsSL https://internetcomputer.org/install.sh)" \
       && for d in /root/.local/bin/dfx /root/.local/share/dfx/bin/dfx; do \
            [ -x "$d" ] && ln -sf "$d" /usr/local/bin/dfx; done \
       && dfx --version) || echo "dfx unavailable (moc still present)"

# Staging directories used by the runner entrypoint.
RUN mkdir -p /workspace /tests/run /opt/runner

ENV PATH=/root/.local/share/solana/install/active_release/bin:$PATH
WORKDIR /workspace
# fu-runner.yml runs this image as a GitHub container job: the steps are the
# entry point, so the image has none. Default (unprivileged) capabilities.
CMD ["bash"]
