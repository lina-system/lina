# Test-only image: the browser host image plus the toolkits and fonts the fixture apps need.
#   docker build -t lina-browser-host:desktop-apps -f test/desktop-apps/Dockerfile --build-arg HOST=lina-browser-host:1079 .
# The build context is services/browser.
ARG HOST=lina-browser-host
FROM ${HOST}
USER root
RUN apt-get update \
 && apt-get install -y --no-install-recommends \
      gir1.2-gtk-3.0 python3-pyqt5 unzip curl fonts-noto-cjk fonts-dejavu-core \
      libgtk-3-0t64 libnss3 libxss1 libasound2t64 libgbm1 libxtst6 \
 && rm -rf /var/lib/apt/lists/*
COPY test/desktop-apps /opt/desktop-apps
# Electron's own installer unpacks nothing but the locales under this Node, so the pinned release zip is fetched,
# checked against the checksum the package ships, and unpacked here.
RUN cd /opt/desktop-apps/lib/ledger \
 && ELECTRON_SKIP_BINARY_DOWNLOAD=1 npm install --no-audit --no-fund --omit=dev \
 && cd node_modules/electron \
 && version="$(node -p "require('./package.json').version")" \
 && zip="electron-v${version}-linux-x64.zip" \
 && curl -fsSL -o "/tmp/$zip" "https://github.com/electron/electron/releases/download/v${version}/${zip}" \
 && echo "$(node -p "require('./checksums.json')['$zip']")  /tmp/$zip" | sha256sum -c - \
 && unzip -q "/tmp/$zip" -d dist && rm "/tmp/$zip" && printf electron > path.txt \
 && chmod -R a+rX /opt/desktop-apps
USER pwuser
