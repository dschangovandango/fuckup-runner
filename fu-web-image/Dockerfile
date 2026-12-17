# Web / mobile runner image (plan: .kilo/plans/2026-12-14-web-mobile-targets.md)
#
# A different image from Dockerfile.gh (which is Foundry + chain toolchains):
# this one audits live web apps, APIs and Android apps. Headless Chromium via
# Playwright, mitmproxy in front of the browser and curl (records every flow as
# evidence and enforces one rate limiter + the identification header), Xvfb for
# headful rendering, and jadx /
# apktool / apkeep for Android static analysis. No live exploitation beyond the
# program's rules of engagement — the proxy and the prompts enforce scope.
FROM ubuntu:24.04

ENV DEBIAN_FRONTEND=noninteractive
ENV PYTHONUNBUFFERED=1
ENV PIP_DISABLE_PIP_VERSION_CHECK=1
ENV PLAYWRIGHT_BROWSERS_PATH=/opt/playwright

RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates curl wget git jq ripgrep unzip xz-utils age \
    python3 python3-dev python3-pip python3-venv \
    default-jre-headless \
    xvfb \
    dnsutils netcat-openbsd golang-go libpcap-dev \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /workspace
# Agent runtime deps, inline (matches fu-runner-image; no requirements file in
# the repo). Web/mobile-specific deps (playwright, mitmproxy) install below.
RUN python3 -m pip install --break-system-packages --no-cache-dir \
    pydantic==2.13.4 httpx==0.28.1 openai==2.44.0 \
    requests python-json-logger

# Playwright + Chromium (headless by default; Xvfb provides a display for headful runs). --with-deps pulls the system libraries Chromium needs.
RUN python3 -m pip install --break-system-packages --no-cache-dir \
      playwright==1.49.0 && \
    python3 -m playwright install --with-deps chromium && \
    python3 -c "import playwright; print('playwright', playwright.__version__)"

# mitmproxy: the recording + rate-limiting proxy. Runs as `mitmdump` with the
# run's addon (scope + rate limit + identification header + flow store).
RUN python3 -m pip install --break-system-packages --no-cache-dir \
      mitmproxy==11.1.3 && \
    mitmdump --version

# Android static analysis: apkeep (fetch from Play / APKPure), jadx (Java /
# Kotlin decompiler), apktool (resources + manifest). Best-effort like the
# chain image's fuzzers: a release outage must not abort the build, and each
# binary is verified so the build log shows what is usable.
RUN mkdir -p /opt/android/jadx /usr/local/bin && \
    (curl -fsSL -o /tmp/apkeep \
       "https://github.com/EFForg/apkeep/releases/latest/download/apkeep-x86_64-unknown-linux-gnu" && \
     install -m 755 /tmp/apkeep /usr/local/bin/apkeep && apkeep --version) \
      || echo "apkeep unavailable; provide APKs out of band" ; \
    (curl -fsSL -o /tmp/jadx.zip \
       "https://github.com/skylot/jadx/releases/latest/download/jadx-1.5.1.zip" && \
     unzip -q -o /tmp/jadx.zip -d /opt/android/jadx && \
     ln -sf /opt/android/jadx/bin/jadx /usr/local/bin/jadx && \
     ln -sf /opt/android/jadx/bin/jadx-gui /usr/local/bin/jadx-gui && jadx --version) \
      || echo "jadx unavailable; manifest-only analysis" ; \
    (curl -fsSL -o /usr/local/bin/apktool \
       "https://raw.githubusercontent.com/iBotPeaches/Apktool/master/scripts/linux/apktool" && \
     curl -fsSL -o /usr/local/bin/apktool.jar \
       "https://github.com/iBotPeaches/Apktool/releases/latest/download/apktool_2.11.1.jar" && \
     chmod +x /usr/local/bin/apktool /usr/local/bin/apktool.jar && apktool --version) \
      || echo "apktool unavailable; jadx-only decompile" ; \
    rm -f /tmp/apkeep /tmp/jadx.zip

# Web recon toolchain — ProjectDiscovery (subfinder/dnsx/httpx/katana/
# nuclei), ffuf and gau, via `go install` (resolves versions). Passive tools
# are always safe; active use (katana/ffuf/nuclei) is gated by the program's
# rules of engagement — nuclei especially, since many programs ban scanners.
ENV GOBIN=/usr/local/bin GOFLAGS=-buildvcs=false
RUN set -eux; \
    for pkg in \
      github.com/projectdiscovery/subfinder/v2/cmd/subfinder@latest \
      github.com/projectdiscovery/dnsx/cmd/dnsx@latest \
      github.com/projectdiscovery/httpx/cmd/httpx@latest \
      github.com/projectdiscovery/katana/cmd/katana@latest \
      github.com/projectdiscovery/nuclei/v3/cmd/nuclei@latest \
      github.com/ffuf/ffuf/v2@latest \
      github.com/lc/gau/v2/cmd/gau@latest ; do \
      go install "$pkg" || echo "install failed: $pkg" ; \
    done; \
    ls -1 /usr/local/bin | grep -E 'subfinder|dnsx|httpx|katana|nuclei|ffuf|gau' || true

RUN mkdir -p /workspace /tests/run /opt/runner /opt/flows
ENV PATH=/usr/local/bin:$PATH

# The agent bundle (agent/ + contracts/) is served live from the host at run
# time, as with the chain image; nothing of it is baked here.
