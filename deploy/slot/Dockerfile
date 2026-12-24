# A slot for building and testing LINA: the toolchains the repository pins and a local PostgreSQL with pgvector, so
# the core's tests start their stores inside the slot and leave with it (core/tests/support). Build it
# from the repository root, so the toolchain files come from the commit being built:
#
#   docker build -f deploy/slot/Dockerfile --build-arg LINA_SOURCE="deploy/slot/Dockerfile@$(git rev-parse HEAD)" \
#       -t lina-slot-build .
#
# It builds on linux/amd64 and linux/arm64, each on a machine of its own architecture (.github/workflows/containers.yml).
#
# It is the base layer of the image contract (docs/core/nodes.md#container-images-for-runs): every node runs it by
# digest, and a task that needs more packages builds a thin layer FROM it.
#
# Run it as an ordinary user (initdb refuses root), with the checkout mounted:
#
#   docker run --rm --init --user "$(id -u):$(id -g)" -v "$PWD:$PWD" -w "$PWD" lina-slot-build cargo nextest run
FROM ubuntu:26.04

# The store's major version and pgvector release (storage/postgres/compose.yaml), from the PostgreSQL project's apt
# repository, whose packages match its Docker image.
ARG PG_MAJOR=15
ARG PGVECTOR_VERSION=0.8.7-2.pgdg26.04+1
ARG NEXTEST_VERSION=0.9.146

ENV DEBIAN_FRONTEND=noninteractive \
    LANG=C.UTF-8 \
    RUSTUP_HOME=/usr/local/rustup \
    CARGO_HOME=/usr/local/cargo \
    PATH=/usr/local/cargo/bin:/usr/lib/postgresql/${PG_MAJOR}/bin:/opt/node/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl gnupg \
    && curl -fsSL https://www.postgresql.org/media/keys/ACCC4CF8.asc | gpg --dearmor -o /usr/share/keyrings/pgdg.gpg \
    && echo "deb [signed-by=/usr/share/keyrings/pgdg.gpg] https://apt.postgresql.org/pub/repos/apt resolute-pgdg main" \
        > /etc/apt/sources.list.d/pgdg.list \
    && apt-get update \
    && apt-get install -y --no-install-recommends \
        build-essential pkg-config libssl-dev cmake ninja-build git jq rsync zstd unzip xz-utils \
        python3 python3-venv \
        "postgresql-${PG_MAJOR}" "postgresql-${PG_MAJOR}-pgvector=${PGVECTOR_VERSION}" \
    && rm -rf /var/lib/apt/lists/*

# Each toolchain file installs what it names (`channel`, `components`, `targets`), so a run never downloads a toolchain.
# The rustup home stays writable: a checkout that pins a newer toolchain installs it into the running slot instead
# of failing.
COPY rust-toolchain.toml /opt/toolchains/root/
COPY agent-runtime/rust-toolchain.toml /opt/toolchains/engine/
RUN curl -fsSL https://sh.rustup.rs | sh -s -- -y --no-modify-path --profile minimal --default-toolchain none \
    && cd /opt/toolchains/root && rustup toolchain install \
    && cd /opt/toolchains/engine && rustup toolchain install \
    && rustup default "$(sed -n 's/^channel = "\(.*\)"$/\1/p' /opt/toolchains/root/rust-toolchain.toml)" \
    && case "$(dpkg --print-architecture)" in \
        amd64) nextest=linux ;; \
        arm64) nextest=linux-arm ;; \
        *) echo "no pinned tools for this architecture" >&2; exit 1 ;; \
    esac \
    && curl -fsSL "https://get.nexte.st/${NEXTEST_VERSION}/${nextest}" | tar -xz -C /usr/local/cargo/bin \
    && rm -rf /usr/local/rustup/downloads /usr/local/rustup/tmp \
    && chmod -R a+w /usr/local/rustup

# Bun's version is the one CI pins; Node is the newest release of CI's major line; ripgrep is the pinned release the
# core's search tests run (.github/actions/pinned-ripgrep), checked against its SHA-256.
COPY .github/workflows/ci.yml .github/actions/pinned-ripgrep/action.yml /opt/pins/
RUN set -eu; \
    case "$(dpkg --print-architecture)" in \
        amd64) bun_arch=x64; node_arch=x64; rg_case=Linux-X64 ;; \
        arm64) bun_arch=aarch64; node_arch=arm64; rg_case=Linux-ARM64 ;; \
    esac; \
    bun="$(sed -n 's/^ *BUN_VERSION: *//p' /opt/pins/ci.yml | head -n 1)"; \
    curl -fsSL -o /tmp/bun.zip "https://github.com/oven-sh/bun/releases/download/bun-v${bun}/bun-linux-${bun_arch}.zip"; \
    unzip -q -j /tmp/bun.zip -d /usr/local/bin; rm /tmp/bun.zip; ln -s bun /usr/local/bin/bunx; \
    node_major="$(sed -n 's/^ *node-version: *"\([0-9]*\)"/\1/p' /opt/pins/ci.yml | head -n 1)"; \
    node="$(curl -fsSL "https://nodejs.org/dist/latest-v${node_major}.x/SHASUMS256.txt" \
        | sed -n "s/.*  \(node-v[0-9.]*-linux-${node_arch}\)\.tar\.xz\$/\1/p")"; \
    mkdir -p /opt/node; curl -fsSL "https://nodejs.org/dist/latest-v${node_major}.x/${node}.tar.xz" \
        | tar -xJ -C /opt/node --strip-components=1; \
    rg="$(sed -n 's/^ *RG_VERSION: *//p' /opt/pins/action.yml)"; \
    rg_name="$(sed -n "/${rg_case})/,/;;/s/.*name=\"\(.*\)\"\$/\1/p" /opt/pins/action.yml | sed "s/\${RG_VERSION}/${rg}/")"; \
    rg_sha="$(sed -n "/${rg_case})/,/;;/s/.*sha=\([0-9a-f]*\).*/\1/p" /opt/pins/action.yml)"; \
    curl -fsSL -o /tmp/rg.tar.gz \
        "https://github.com/BurntSushi/ripgrep/releases/download/${rg}/${rg_name}.tar.gz"; \
    echo "${rg_sha}  /tmp/rg.tar.gz" | sha256sum -c -; \
    tar -xzf /tmp/rg.tar.gz -C /usr/local/bin --strip-components=1 --wildcards '*/rg'; rm /tmp/rg.tar.gz; \
    bun --version; node --version; rg --version | head -n 1; cargo nextest --version | head -n 1; \
    pg_config --sharedir; test -f "$(pg_config --sharedir)/extension/vector.control"

# The app's browser tests (app/playwright.config.ts) run in Chromium and WebKit. Playwright installs both browsers and
# the system libraries they load, as CI does with `npx playwright install --with-deps`. The version is the app's
# @playwright/test in app/package.json. The browser folder stays writable, so a run whose app pins a newer Playwright
# can add its browsers with `npx playwright install chromium webkit` (without --with-deps: the slot has no root).
ARG PLAYWRIGHT_VERSION=1.64.1
ENV PLAYWRIGHT_BROWSERS_PATH=/opt/ms-playwright
RUN cd /tmp \
    && npx -y "playwright@${PLAYWRIGHT_VERSION}" install --with-deps chromium webkit \
    && rm -rf /var/lib/apt/lists/* /root/.npm \
    && chmod -R a+w /opt/ms-playwright

# A run under any user id gets a passwd entry (initdb and git look the user up) and a writable home and cargo home.
RUN chmod a+w /etc/passwd
COPY deploy/slot/entry.sh /usr/local/bin/slot-entry
ENTRYPOINT ["/usr/local/bin/slot-entry"]
CMD ["bash"]

# Last, so a new commit reuses every layer above.
ARG LINA_OWNER=lina
ARG LINA_SOURCE=deploy/slot/Dockerfile
LABEL lina.image.role=base lina.owner="${LINA_OWNER}" lina.source="${LINA_SOURCE}"
