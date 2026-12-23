# A Linux PC for scripts/smoke.sh: systemd, logind, polkit, a firewall and a
# desktop (Xvfb with Openbox) for the user "oma". To each other two of them are
# PCs in the same network.
FROM ubuntu:24.04
ARG http_proxy
ARG https_proxy
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
        systemd systemd-sysv dbus dbus-user-session libpam-systemd polkitd pkexec sudo firewalld iproute2 procps \
        xvfb openbox xdotool x11-utils imagemagick fonts-dejavu-core desktop-file-utils python3 \
    && apt-get clean
RUN useradd -m -s /bin/bash -c "Oma" oma && echo oma:oma | chpasswd \
    && systemctl disable firewalld \
    && systemctl mask getty.target console-getty.service systemd-networkd.service systemd-resolved.service
# The password dialog of a desktop is not what is tested.
COPY 49-smoke.rules /etc/polkit-1/rules.d/
COPY desktop.service /etc/systemd/system/
COPY desktop /usr/local/bin/
RUN chmod 755 /usr/local/bin/desktop && systemctl enable desktop.service
STOPSIGNAL SIGRTMIN+3
CMD ["/sbin/init"]
