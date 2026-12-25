#!/bin/sh
# SPDX-License-Identifier: AGPL-3.0-or-later
# Copyright (C) 2026 WittyWilla and contributors
#
# Installs WittyRelay as a service on Linux or macOS and shows its relay code. Paste one line:
#
#   curl -fsSL https://raw.githubusercontent.com/wittywilla/WittyRelay/main/install.sh | sudo sh
#
# It asks nothing. The same line again updates it, and keeps its codes. After `sudo sh -s --` it also takes:
#   203.0.113.5          this computer's public address (or name), when it doesn't find it by itself
#   --key KEY            the key of the first code, as WittyMediaServer puts it in the line it makes
#   --public             a relay for everybody: it asks three things (docs/PUBLIC.md)
#   --file wittyrelay    a program already on this computer, instead of downloading one
#   --remove             takes it away again, its codes too (the firewall opening stays)
#
# The whole of it is a function called on the last line, so that a download cut short does nothing.
set -eu

main() {
  from=${WITTYRELAY_FROM:-https://github.com/wittywilla/WittyRelay/releases/latest/download}
  address='' key='' file='' remove='' public=''
  while [ $# -gt 0 ]; do
    case $1 in
      --key) key=${2:-}; shift ;;
      --file) file=${2:-}; shift ;;
      --remove) remove=1 ;;
      --public) public=1 ;;
      --*) stop "I don't know $1." ;;
      *) address="${address:+$address,}$1" ;;
    esac
    shift
  done
  # These end up in a settings file: only what an address or a key is made of.
  case $address in *[!A-Za-z0-9.:,-]*) stop "$address is not an address or a name." ;; esac
  case $key in *[!0-9a-f]*) stop "The key was not copied whole. Copy the line again." ;; esac

  [ "$(id -u)" = 0 ] || stop "This needs the administrator: put sudo before sh in the line."
  case $(uname -s) in
    Linux) os=linux data=/var/lib/wittyrelay ;;
    Darwin) os=macos data=/usr/local/var/wittyrelay ;;
    *) stop "WittyRelay installs itself on Linux and macOS. For Windows there is a program to download." ;;
  esac
  bin=/usr/local/bin/wittyrelay
  env=/etc/wittyrelay.env
  unit=/etc/systemd/system/wittyrelay.service
  rc=/etc/init.d/wittyrelay
  plist=/Library/LaunchDaemons/org.wittywilla.wittyrelay.plist
  if [ -d /run/systemd/system ]; then service=systemd
  elif [ $os = macos ]; then service=launchd
  elif command -v rc-service >/dev/null 2>&1; then service=openrc
  else stop "This Linux has neither systemd nor OpenRC, so nothing would start WittyRelay again after a restart. Use Docker here."
  fi

  [ -z "$remove" ] || { take_away; exit 0; }

  work=$(mktemp -d)
  trap 'rm -rf "$work"' EXIT
  fetch
  say "Installing"
  install_program
  make_user
  write_settings
  open_ports
  start_service
  if [ -n "$public" ]; then show_public; else show; fi
}

say() { printf '\n==> %s\n' "$1"; }
stop() { printf '\nWittyRelay was not installed: %s\n' "$1" >&2; exit 1; }

get() { # get <address> <file>
  if command -v curl >/dev/null 2>&1; then curl -fsSL --proto '=https' --retry 3 --connect-timeout 15 -o "$2" "$1"
  elif command -v wget >/dev/null 2>&1; then wget -q -O "$2" "$1"
  else stop "Neither curl nor wget is here to download with."
  fi
}

fetch() {
  if [ -n "$file" ]; then
    [ -f "$file" ] || stop "There is no file $file."
    cp "$file" "$work/wittyrelay"
  else
    case $(uname -m) in
      x86_64 | amd64) cpu=x86_64 ;;
      aarch64 | arm64) cpu=aarch64 ;;
      armv7* | armv8l) cpu=armv7 ;;
      *) stop "There is no WittyRelay for this kind of processor ($(uname -m))." ;;
    esac
    name=wittyrelay-$os-$cpu
    say "Downloading WittyRelay"
    get "$from/$name" "$work/wittyrelay" || stop "The download didn't work. Check this computer's internet connection and paste the line again."
    get "$from/SHA256SUMS" "$work/sums" || stop "The list of checksums couldn't be downloaded. Paste the line again."
    want=$(awk -v n="$name" '$2 == n || $2 == "*" n { print $1 }' "$work/sums")
    if command -v sha256sum >/dev/null 2>&1; then have=$(sha256sum "$work/wittyrelay")
    else have=$(shasum -a 256 "$work/wittyrelay")
    fi
    [ -n "$want" ] && [ "$want" = "${have%% *}" ] || stop "The download was damaged. Paste the line again."
  fi
  chmod 755 "$work/wittyrelay"
  "$work/wittyrelay" version >/dev/null 2>&1 || stop "The program doesn't run on this computer."
}

install_program() {
  mkdir -p /usr/local/bin
  # Beside the old one and then in its place: one that runs can't be written over.
  cp "$work/wittyrelay" "$bin.new"
  chmod 755 "$bin.new"
  mv -f "$bin.new" "$bin"
}

make_user() {
  mkdir -p "$data"
  if [ $os = linux ]; then
    if ! id wittyrelay >/dev/null 2>&1; then
      nologin=$(command -v nologin || echo /bin/false)
      if command -v useradd >/dev/null 2>&1; then
        useradd --system --home-dir "$data" --no-create-home --shell "$nologin" wittyrelay
      else
        addgroup -S wittyrelay 2>/dev/null || true
        adduser -S -D -H -h "$data" -s "$nologin" -G wittyrelay wittyrelay
      fi
    fi
    chown -R wittyrelay "$data"
  fi
  chmod 700 "$data"
}

write_settings() {
  # What was said the last time stays, unless something else is said now.
  old() { [ ! -f $env ] || sed -n "s/^$1=//p" $env; }
  [ -n "$address" ] || address=$(old WITTYRELAY_ADDRESS)
  [ -n "$key" ] || key=$(old WITTYRELAY_FIRST_KEY)
  [ -z "$(old WITTYRELAY_STATE)" ] || public=1
  umask 077
  {
    echo "# Written by WittyRelay's installer."
    echo "WITTYRELAY_DATA_DIR=$data"
    [ -z "$address" ] || echo "WITTYRELAY_ADDRESS=$address"
    [ -z "$key" ] || echo "WITTYRELAY_FIRST_KEY=$key"
    # Its owner's page only for this computer itself, and the page everybody may see.
    [ -z "$public" ] || printf 'WITTYRELAY_ADMIN=127.0.0.1:8081\nWITTYRELAY_STATE=:80\n'
  } >$env
  umask 022
}

open_ports() {
  [ $os = linux ] || return 0
  # Room for fast lines: the usual limit holds one film back.
  printf 'net.core.rmem_max=7500000\nnet.core.wmem_max=7500000\n' >/etc/sysctl.d/90-wittyrelay.conf 2>/dev/null || true
  sysctl -q -p /etc/sysctl.d/90-wittyrelay.conf >/dev/null 2>&1 || true
  for port in ${public:+80} 443 4001; do
    if command -v ufw >/dev/null 2>&1 && ufw status 2>/dev/null | grep -q '^Status: active'; then
      ufw allow "$port"/tcp >/dev/null; ufw allow "$port"/udp >/dev/null
    elif command -v firewall-cmd >/dev/null 2>&1 && firewall-cmd -q --state 2>/dev/null; then
      firewall-cmd -q --permanent --add-port="$port"/tcp --add-port="$port"/udp
      firewall-cmd -q --add-port="$port"/tcp --add-port="$port"/udp
    fi
    # A computer already using 443 for a web site gets 4001; otherwise 443 is all there is to open.
    [ "$port" = 80 ] || port_taken || break
  done
}

port_taken() {
  [ ! -f $unit ] && [ ! -f $rc ] || return 1
  command -v ss >/dev/null 2>&1 && ss -Hltn 'sport = :443' 2>/dev/null | grep -q .
}

start_service() {
  ports=443,4001${public:+,80}
  case $service in
    systemd)
      cat >$unit <<UNIT
[Unit]
Description=WittyRelay
Documentation=https://github.com/wittywilla/WittyRelay
Wants=network-online.target
After=network-online.target

[Service]
User=wittyrelay
EnvironmentFile=$env
# Some rented computers come with a firewall that belongs to no firewall program.
ExecStartPre=-+/bin/sh -c 'for f in iptables ip6tables; do \$\$f -S INPUT 2>/dev/null | grep -qE "^-P INPUT DROP|-j (REJECT|DROP)" || continue; for p in tcp udp; do \$\$f -C INPUT -p \$\$p -m multiport --dports $ports -j ACCEPT 2>/dev/null || \$\$f -I INPUT -p \$\$p -m multiport --dports $ports -j ACCEPT; done; done'
ExecStart=$bin
ExecReload=/bin/kill -HUP \$MAINPID
Restart=always
RestartSec=2
LimitNOFILE=65536
AmbientCapabilities=CAP_NET_BIND_SERVICE
CapabilityBoundingSet=CAP_NET_BIND_SERVICE
NoNewPrivileges=yes
ProtectSystem=strict
ReadWritePaths=$data
ProtectHome=yes
PrivateTmp=yes
PrivateDevices=yes
ProtectKernelTunables=yes
ProtectKernelModules=yes
ProtectControlGroups=yes
RestrictAddressFamilies=AF_INET AF_INET6 AF_UNIX AF_NETLINK
RestrictNamespaces=yes
LockPersonality=yes
MemoryDenyWriteExecute=yes
SystemCallArchitectures=native

[Install]
WantedBy=multi-user.target
UNIT
      systemctl daemon-reload
      systemctl -q enable wittyrelay
      systemctl restart wittyrelay
      ;;
    openrc)
      cat >$rc <<'RC'
#!/sbin/openrc-run
description="WittyRelay"
command=/usr/local/bin/wittyrelay
command_user=wittyrelay
command_background=yes
pidfile=/run/wittyrelay.pid
supervisor=supervise-daemon
capabilities="^cap_net_bind_service"
depend() { need net; after firewall; }
start_pre() { set -a; . /etc/wittyrelay.env; set +a; }
RC
      chmod 755 $rc
      rc-update -q add wittyrelay default
      rc-service wittyrelay restart
      ;;
    launchd)
      cat >$plist <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>Label</key><string>org.wittywilla.wittyrelay</string>
  <key>ProgramArguments</key><array><string>/bin/sh</string><string>-c</string><string>set -a; . $env; exec $bin</string></array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
  <key>StandardErrorPath</key><string>/var/log/wittyrelay.log</string>
  <key>StandardOutPath</key><string>/var/log/wittyrelay.log</string>
</dict></plist>
PLIST
      launchctl bootout system $plist 2>/dev/null || true
      launchctl bootstrap system $plist
      ;;
  esac
}

show() {
  say "Checking"
  n=0
  until "$bin" status >"$work/status" 2>&1 && ! grep -q "isn't known yet" "$work/status"; do
    n=$((n + 1))
    if [ $n -ge 20 ]; then break; fi
    sleep 1
  done
  cat "$work/status"
  "$bin" code >"$work/code" 2>&1 || true
  # A start-up script has nobody watching: what it says is on the provider's page for this computer's screen.
  if [ ! -t 1 ] && [ -w /dev/console ]; then cat "$work/code" >/dev/console 2>/dev/null || true; fi
  cat "$work/code"
  if [ $os = linux ]; then
    echo "If your provider's page for this computer has a firewall of its own, let TCP and UDP $(sed -n 's/.*on port \([0-9]*\).*/\1/p' "$work/status") in there."
  fi
  echo "To see the code again: sudo wittyrelay code"
}

show_public() {
  say "Checking"
  n=0
  until "$bin" status >"$work/status" 2>&1; do
    n=$((n + 1))
    [ $n -lt 20 ] || { cat "$work/status"; exit 1; }
    sleep 1
  done
  # The line came through a pipe, so the answers come from the terminal itself.
  if (: </dev/tty) 2>/dev/null; then "$bin" public </dev/tty
  else echo "To open it to everybody: sudo wittyrelay public"
  fi
  if [ $os = linux ]; then
    echo "If your provider's page for this computer has a firewall of its own, let TCP and UDP $(sed -n 's/.*on port \([0-9]*\).*/\1/p' "$work/status") and TCP 80 in there."
  fi
}

take_away() {
  say "Taking WittyRelay away"
  case $service in
    systemd) systemctl -q disable --now wittyrelay 2>/dev/null || true; rm -f $unit; systemctl daemon-reload ;;
    openrc) rc-service wittyrelay stop 2>/dev/null || true; rc-update -q del wittyrelay default 2>/dev/null || true; rm -f $rc ;;
    launchd) launchctl bootout system $plist 2>/dev/null || true; rm -f $plist ;;
  esac
  rm -f "$bin" $env /etc/sysctl.d/90-wittyrelay.conf
  rm -rf "$data"
  [ $os = macos ] || userdel wittyrelay 2>/dev/null || deluser wittyrelay 2>/dev/null || true
  echo "Gone. Take the relay out of WittyMediaServer too: Settings, Away from home."
  [ $os = macos ] || echo "The opening for port 443 in this computer's firewall was left, in case something else uses it."
}

main "$@"
