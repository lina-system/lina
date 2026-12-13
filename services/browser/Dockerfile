# The browser host: one Chromium per daemon, one browser context per run. Chromium runs with its own sandbox
# (`chromiumSandbox: true`); the daemon refuses to start as root, and the image holds no secret.
#
# Run it with these hardening flags, which Chromium's sandbox needs and nothing else:
#
#   docker run --rm -p 127.0.0.1:7300:7300 \
#     --user pwuser --cap-drop=ALL --cap-add=SYS_CHROOT \
#     --security-opt seccomp=seccomp_profile.json \
#     --read-only --tmpfs /tmp:rw,size=512m \
#     --memory 2g --pids-limit 512 \
#     lina-browser-host
#
# `seccomp_profile.json` is Playwright's profile (https://github.com/microsoft/playwright/blob/main/utils/docker/seccomp_profile.json).
# Runs write under the `runDir` the caller names, so mount that folder writable if it is not under /tmp.
# To serve POST /v1/tasks, mount the engine read-only and give it an exec-capable home, because the engine loads its
# native add-on from there and /tmp is noexec:
#   -v <lina-engine>:/opt/lina-engine:ro --tmpfs /engine:rw,exec,size=768m,uid=1000,gid=1000 \
#   ... node src/main.ts --host 0.0.0.0 --port 7300 --engine /opt/lina-engine --engine-home /engine --model <id> --model-url <url>
FROM mcr.microsoft.com/playwright:v1.64.1-noble

WORKDIR /app
COPY package.json package-lock.json ./
RUN npm ci --omit=dev --no-audit --no-fund
COPY src ./src

USER pwuser
EXPOSE 7300
CMD ["node", "src/main.ts", "--host", "0.0.0.0", "--port", "7300"]
