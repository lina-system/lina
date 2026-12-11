# A clean Linux machine for scripts/release/check_install.sh: systemd as PID 1, Docker with its Compose plugin running
# inside, and one plain user in the docker group whose systemd user session starts at boot (linger). It holds nothing
# of LINA. Run it privileged with a volume on /var/lib/docker, so the inner Docker has a filesystem it can layer on.
FROM ubuntu:24.04

ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        systemd systemd-sysv dbus dbus-user-session libpam-systemd \
        docker.io docker-compose-v2 curl git ca-certificates \
    && rm -rf /var/lib/apt/lists/*

# The files `loginctl enable-linger lina` writes; systemd is not running while the image builds.
RUN useradd --create-home --shell /bin/bash --groups docker,systemd-journal lina \
    && mkdir -p /var/lib/systemd/linger \
    && touch /var/lib/systemd/linger/lina

# The inner Docker's default (containerd's snapshotter) cannot unpack image layers inside a container; the classic
# overlay2 driver can.
RUN mkdir -p /etc/docker && echo '{"storage-driver": "overlay2"}' > /etc/docker/daemon.json

STOPSIGNAL SIGRTMIN+3
CMD ["/sbin/init"]
