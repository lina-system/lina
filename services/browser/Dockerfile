# The browser host: one Chromium per daemon, one browser context per run. Chromium runs with its own sandbox
# (`chromiumSandbox: true`); the daemon refuses to start as root, and the image holds no secret.
#
# Pages leave only through a node's outbound gate: the daemon exits unless HTTP_PROXY names one it can reach, and it needs
# the gate's CA file in NODE_EXTRA_CA_CERTS for https pages. A node's container slot has both, on the container's own
# loopback. The gate of a whole-device node listens on that machine's 127.0.0.1, which a container on Docker's default
# network cannot reach: with that gate the command below ends at the start check, and the daemon runs beside the node
# instead.
#
# Run it with these hardening flags, which Chromium's sandbox needs and nothing else:
#
#   docker run --rm -p 127.0.0.1:7300:7300 \
#     --user pwuser --cap-drop=ALL --cap-add=SYS_CHROOT \
#     --security-opt seccomp=seccomp_profile.json \
#     --read-only --tmpfs /tmp:rw,size=512m \
#     --memory 2g --pids-limit 512 --init \
#     -e HTTP_PROXY=<gate> -e NODE_EXTRA_CA_CERTS=<CA file> -v <CA file>:<CA file>:ro \
#     lina-browser-host
#
# A run that names desktop apps also gets its own Xvfb, window manager and D-Bus session bus with AT-SPI2, started
# by the daemon inside the same container and stopped when the run is released. They need no other flag: no host
# X11 socket, no /dev/uinput, no extra capability. Nothing of the desktop starts with the container. `--init` reaps
# the processes that the desktop's apps leave behind when they exit.
#
# `seccomp_profile.json` is Playwright's profile (https://github.com/microsoft/playwright/blob/main/utils/docker/seccomp_profile.json).
# Runs write under the `runDir` the caller names, so mount that folder writable if it is not under /tmp.
# To serve POST /v1/tasks, mount the engine read-only and give it an exec-capable home, because the engine loads its
# native add-on from there and /tmp is noexec:
#   -v <lina-agent-runtime>:/opt/lina-agent-runtime:ro --tmpfs /engine:rw,exec,size=768m,uid=1000,gid=1000 \
#   ... node src/main.ts --host 0.0.0.0 --port 7300 --engine /opt/lina-agent-runtime --engine-home /engine --model <id> --model-url <url>
FROM mcr.microsoft.com/playwright:v1.64.1-noble

USER root
RUN apt-get update \
 && apt-get install -y --no-install-recommends \
      xvfb xauth x11-utils x11-xserver-utils xdotool openbox dbus at-spi2-core python3-gi gir1.2-atspi-2.0 \
 && rm -rf /var/lib/apt/lists/*

WORKDIR /app
COPY package.json package-lock.json ./
RUN npm ci --omit=dev --no-audit --no-fund
COPY src ./src

USER pwuser
EXPOSE 7300
CMD ["node", "src/main.ts", "--host", "0.0.0.0", "--port", "7300"]
