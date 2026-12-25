// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! A small internet of Linux network namespaces: computers, home routers, providers' routers and the lines between
//! them. The routers are the kernel's own (nftables, conntrack), which is what most real ones run, and the lines are
//! netem's. All of it lives inside `unshare -Urnm`: nothing of the computer's own network is seen or changed, and it
//! is gone when the testbed ends.

use std::{
    io::{self, Write},
    net::{Ipv4Addr, Ipv6Addr},
    process::{Command, Stdio},
    sync::Mutex,
};

/// Which port a router shows to the outside.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Shows {
    /// The same one whoever is spoken to: a hole can be punched.
    Same,
    /// Another for each address spoken to ("symmetric"): nobody can guess it.
    PerTarget,
}

/// A line's delay one way, its losses and its speed.
#[derive(Clone, Copy, Debug)]
pub struct Line {
    pub delay_ms: f64,
    pub jitter_ms: f64,
    /// Of 1.
    pub loss: f64,
    /// Megabits a second.
    pub up: f64,
    pub down: f64,
}

#[derive(Clone, Debug)]
pub struct Gate {
    pub outside: Ipv4Addr,
    /// The network inside, a /24. Its router is `.1`.
    pub inside: [u8; 3],
    /// The IPv6 network inside, a /64. Its router is `::1`.
    pub inside6: Option<[u16; 4]>,
    /// The provider's router this one is behind.
    pub up: Option<usize>,
    pub shows: Shows,
    pub udp: bool,
    /// Only TCP to 443, and only what begins as TLS does.
    pub web_only: bool,
    /// Opens ports when asked (UPnP and NAT-PMP).
    pub opens: bool,
    pub line: Option<Line>,
}

impl Gate {
    /// The address of what is upstream, on the line between.
    fn hop(&self) -> &'static str {
        if self.up.is_some() {
            "169.254.2.1"
        } else {
            "169.254.1.1"
        }
    }
}

struct Made {
    name: String,
    gate: Gate,
    /// How many networks and computers hang on it.
    below: u32,
}

struct Inner {
    gates: Vec<Made>,
    hosts: Vec<String>,
    links: u32,
}

/// One internet, for one row.
pub struct World {
    /// Goes before every name, so that rows run side by side.
    tag: String,
    inner: Mutex<Inner>,
}

/// Runs lines of shell; what fails says which line it was.
fn sh(script: &str) -> io::Result<()> {
    let mut child = Command::new("sh")
        .args(["-e", "-x"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    if let Some(mut input) = child.stdin.take() {
        input.write_all(script.as_bytes())?;
    }
    let out = child.wait_with_output()?;
    if out.status.success() {
        return Ok(());
    }
    let said = String::from_utf8_lossy(&out.stderr);
    let last: Vec<&str> = said.lines().rev().take(3).collect();
    Err(io::Error::other(format!(
        "the simulated network: {}",
        last.join(" < ")
    )))
}

/// Once, before the first world: the folder `ip netns` keeps its names in, for this program alone.
pub fn prepare() -> io::Result<()> {
    sh("mount -t tmpfs none /run\nmkdir -p /run/netns\n\
         at=$(readlink -m /etc/resolv.conf)\ncase $at in /run/*) mkdir -p ${at%/*}; echo nameserver 192.0.2.53 >$at ;; esac\n\
         ip link set lo up\n")
}

const SYSCTLS: &str = "net.ipv4.ip_forward=1 net.ipv6.conf.all.forwarding=1 net.ipv4.conf.all.rp_filter=0 \
    net.ipv4.conf.default.rp_filter=0 net.ipv6.conf.all.accept_dad=0 net.ipv6.conf.default.accept_dad=0";

fn netem(delay: &Line, mbit: f64) -> String {
    format!(
        "delay {:.1}ms {:.1}ms loss {:.2}% rate {:.0}kbit limit 600",
        delay.delay_ms,
        delay.jitter_ms,
        delay.loss * 100.0,
        mbit * 1000.0
    )
}

impl World {
    pub fn new(nth: usize) -> io::Result<World> {
        let tag = format!("w{nth}");
        sh(&format!(
            "ip netns add {tag}net\nip -n {tag}net link set lo up\n\
             ip netns exec {tag}net sysctl -qw {SYSCTLS}\n"
        ))?;
        Ok(World {
            tag,
            inner: Mutex::new(Inner {
                gates: Vec::new(),
                hosts: Vec::new(),
                links: 0,
            }),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The namespace of a computer.
    pub fn space(&self, host: usize) -> String {
        self.lock().hosts[host].clone()
    }

    /// The namespace that is upstream of a router or computer with a public address, and the name of its end there.
    fn above(&self, up: Option<usize>) -> (String, String) {
        let mut w = self.lock();
        w.links += 1;
        let end = format!("l{}", w.links);
        match up {
            None => (format!("{}net", self.tag), end),
            Some(g) => {
                w.gates[g].below += 1;
                (w.gates[g].name.clone(), end)
            }
        }
    }

    /// A router, connected to the internet or to its provider's.
    pub fn gate(&self, gate: Gate) -> io::Result<usize> {
        let nth = self.lock().gates.len();
        let name = format!("{}g{nth}", self.tag);
        let (above, end) = self.above(gate.up);
        let mut s = format!(
            "ip netns add {name}\nip -n {name} link set lo up\nip netns exec {name} sysctl -qw {SYSCTLS} \
             net.netfilter.nf_conntrack_udp_timeout=30 net.netfilter.nf_conntrack_udp_timeout_stream=120\n\
             ip link add {end} netns {above} type veth peer name wan netns {name}\n\
             ip -n {above} link set {end} gso_max_segs 1 up\nip -n {name} link set wan gso_max_segs 1 up\n\
             ip -n {above} addr add {hop}/32 dev {end}\nip -n {above} addr add fe80::1/64 dev {end} nodad\n\
             ip -n {name} addr add fe80::2/64 dev wan nodad\n\
             ip -n {name} addr add {out}/32 dev wan\nip -n {above} route add {out}/32 dev {end}\n\
             ip -n {name} route add default via {hop} dev wan onlink src {out}\n\
             ip -n {name} -6 route add default via fe80::1 dev wan\n",
            out = gate.outside,
            // Two routers in a row have different neighbours.
            hop = gate.hop(),
        );
        if let Some(line) = &gate.line {
            s += &format!(
                "ip netns exec {name} tc qdisc add dev wan root netem {}\n\
                 ip netns exec {above} tc qdisc add dev {end} root netem {}\n",
                netem(line, line.up),
                netem(line, line.down)
            );
        }
        if let Some([a, b, c, d]) = gate.inside6 {
            s += &format!(
                "ip -n {above} -6 route add {a:x}:{b:x}:{c:x}:{d:x}::/64 via fe80::2 dev {end}\n"
            );
        }
        // What isn't an answer is dropped, unseen by the router itself, as routers at home do.
        let mut forward = String::from("ct state established,related accept; ");
        if gate.web_only {
            forward = "iifname \"wan\" ct state established accept; iifname \"wan\" drop; tcp dport != 443 drop; \
                meta l4proto udp drop; ct mark 1 accept; tcp dport 443 @ih,0,8 0x16 ct mark set 1 accept; \
                tcp flags & psh == psh drop; tcp dport 443 accept; drop; "
                .into();
        } else if !gate.udp {
            forward = "meta l4proto udp drop; ct state established,related accept; ".into();
        }
        let masquerade = match gate.shows {
            Shows::Same => "masquerade",
            Shows::PerTarget => "masquerade fully-random",
        };
        s += &format!(
            "ip netns exec {name} nft -f - <<'NFT'\n\
             table inet gate {{\n\
              chain input {{ type filter hook input priority 0; ct state established,related accept; \
                iifname \"wan\" meta l4proto {{ tcp, udp }} drop; }}\n\
              chain forward {{ type filter hook forward priority 0; {forward} jump opened; \
                iifname \"wan\" drop; }}\n\
              chain opened {{ }}\n\
             }}\n\
             table ip nat {{ chain post {{ type nat hook postrouting priority 100; oifname \"wan\" {masquerade}\n }}\n}}\n\
             NFT\n"
        );
        sh(&s)?;
        let opens = gate.opens;
        self.lock().gates.push(Made {
            name: name.clone(),
            gate,
            below: 0,
        });
        if opens {
            self.opener(nth)?;
        }
        Ok(nth)
    }

    /// The service that opens ports, the same one many real routers run.
    pub fn opener(&self, nth: usize) -> io::Result<()> {
        let (name, inside) = {
            let gates = &self.lock().gates;
            (gates[nth].name.clone(), gates[nth].gate.inside)
        };
        let name = name.as_str();
        // It listens on the network inside, which has to be there first.
        self.bridge(name, inside)?;
        let conf = std::env::temp_dir().join(format!("{name}-upnp.conf"));
        std::fs::write(
            &conf,
            format!(
                "ext_ifname=wan\nlistening_ip=br0\nenable_natpmp=yes\nenable_upnp=yes\nsecure_mode=yes\n\
                 system_uptime=yes\nuuid=00000000-0000-0000-0000-00000000{nth:04}\n\
                 upnp_table_name=miniupnpd\nupnp_nat_table_name=miniupnpd\n\
                 allow 1024-65535 {}.{}.{}.0/24 1024-65535\ndeny 0-65535 0.0.0.0/0 0-65535\n",
                inside[0], inside[1], inside[2]
            ),
        )?;
        // Its own tables: what it opens has to get past the router's forward chain, which asks by mark.
        sh(&format!(
            "ip netns exec {name} nft -f - <<'NFT'\n\
             table inet miniupnpd {{\n\
              chain forward {{ type filter hook forward priority -10; jump miniupnpd; }}\n\
              chain miniupnpd {{ }}\n\
              chain prerouting {{ type nat hook prerouting priority dstnat; jump prerouting_miniupnpd; }}\n\
              chain prerouting_miniupnpd {{ }}\n\
              chain postrouting {{ type nat hook postrouting priority 90; jump postrouting_miniupnpd; }}\n\
              chain postrouting_miniupnpd {{ }}\n\
             }}\n\
             add rule inet gate opened ct status dnat accept\n\
             NFT\n"
        ))?;
        Command::new("ip")
            .args(["netns", "exec", name, "miniupnpd", "-d", "-f"])
            .arg(&conf)
            .args(["-P", &format!("/run/{name}-upnp.pid")])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(conf.with_extension("log"))?)
            .spawn()?;
        Ok(())
    }

    /// The switch inside a router, made with the first computer on it.
    fn bridge(&self, name: &str, inside: [u8; 3]) -> io::Result<()> {
        let [a, b, c] = inside;
        sh(&format!(
            "ip -n {name} link show br0 >/dev/null 2>&1 && exit 0\n\
             ip -n {name} link add br0 type bridge\nip -n {name} link set br0 up\n\
             ip -n {name} addr add {a}.{b}.{c}.1/24 dev br0\nip -n {name} addr add fe80::1/64 dev br0 nodad\n"
        ))
    }

    /// A computer, on no network yet.
    pub fn host(&self) -> io::Result<usize> {
        let nth = self.lock().hosts.len();
        let name = format!("{}h{nth}", self.tag);
        sh(&format!(
            "ip netns add {name}\nip -n {name} link set lo up\nip netns exec {name} sysctl -qw \
             net.ipv4.ip_unprivileged_port_start=0 net.ipv6.conf.all.accept_dad=0 net.ipv6.conf.default.accept_dad=0\n"
        ))?;
        self.lock().hosts.push(name);
        Ok(nth)
    }

    /// Puts a computer on a network, off the one it was on. Without a router it has these addresses of its own.
    pub fn joins(
        &self,
        host: usize,
        v4: Option<Ipv4Addr>,
        v6: Option<Ipv6Addr>,
        gate: Option<usize>,
    ) -> io::Result<()> {
        let name = self.space(host);
        let _ = sh(&format!("ip -n {name} link del eth0"));
        let mut s;
        if let Some(g) = gate {
            let (router, inside, inside6) = {
                let w = self.lock();
                (
                    w.gates[g].name.clone(),
                    w.gates[g].gate.inside,
                    w.gates[g].gate.inside6,
                )
            };
            self.bridge(&router, inside)?;
            let (_, end) = self.above(gate);
            let [a, b, c] = inside;
            s = format!(
                "ip link add {end} netns {router} type veth peer name eth0 netns {name}\n\
                 ip -n {router} link set {end} gso_max_segs 1 master br0 up\n\
                 ip -n {name} link set eth0 gso_max_segs 1 up\n"
            );
            if let Some(v4) = v4 {
                s += &format!(
                    "ip -n {name} addr add {v4}/24 dev eth0\nip -n {name} route add default via {a}.{b}.{c}.1\n"
                );
            }
            if let (Some(v6), Some([a, b, c, d])) = (v6, inside6) {
                s += &format!(
                    "ip -n {name} addr add {v6}/64 dev eth0 nodad\n\
                     ip -n {name} -6 route add default via fe80::1 dev eth0\n\
                     ip -n {router} -6 route replace {a:x}:{b:x}:{c:x}:{d:x}::/64 dev br0\n"
                );
            }
        } else {
            let (net, end) = self.above(None);
            s = format!(
                "ip link add {end} netns {net} type veth peer name eth0 netns {name}\n\
                 ip -n {net} link set {end} gso_max_segs 1 up\nip -n {name} link set eth0 gso_max_segs 1 up\n\
                 ip -n {net} addr add 169.254.1.1/32 dev {end}\nip -n {net} addr add fe80::1/64 dev {end} nodad\n"
            );
            if let Some(v4) = v4 {
                s += &format!(
                    "ip -n {name} addr add {v4}/32 dev eth0\nip -n {net} route add {v4}/32 dev {end}\n\
                     ip -n {name} route add default via 169.254.1.1 dev eth0 onlink\n"
                );
            }
            if let Some(v6) = v6 {
                s += &format!(
                    "ip -n {name} addr add {v6}/128 dev eth0 nodad\nip -n {net} -6 route add {v6}/128 dev {end}\n\
                     ip -n {name} -6 route add default via fe80::1 dev eth0\n"
                );
            }
        }
        sh(&s)
    }

    /// The provider gives a router another address.
    pub fn new_address(&self, gate: usize, outside: Ipv4Addr) -> io::Result<()> {
        let (name, old, hop) = {
            let mut w = self.lock();
            let g = &mut w.gates[gate];
            let old = std::mem::replace(&mut g.gate.outside, outside);
            (g.name.clone(), old, g.gate.hop())
        };
        let net = format!("{}net", self.tag);
        sh(&format!(
            "end=$(ip -n {net} -o route show {old}/32 | sed 's/.*dev \\([^ ]*\\).*/\\1/')\n\
             ip -n {name} addr add {outside}/32 dev wan\nip -n {net} route add {outside}/32 dev $end\n\
             ip -n {name} route replace default via {hop} dev wan onlink src {outside}\n\
             ip -n {name} addr del {old}/32 dev wan\nip -n {net} route del {old}/32\n\
             ip netns exec {name} conntrack -F 2>/dev/null\n"
        ))
    }

    /// Somebody opens a port by hand in the router's settings, to the computer it is for.
    pub fn open_port(&self, gate: usize, port: u16, to: Ipv4Addr) -> io::Result<()> {
        let name = self.lock().gates[gate].name.clone();
        sh(&format!(
            "ip netns exec {name} nft -f - <<'NFT'\n\
             table ip byhand {{\n\
              chain pre {{\n\
               type nat hook prerouting priority dstnat;\n\
               iifname \"wan\" meta l4proto {{ tcp, udp }} th dport {port} dnat to {to}\n\
              }}\n\
             }}\n\
             insert rule inet gate forward ct status dnat accept\nNFT\n"
        ))
    }

    /// Lets no more than so many kilobytes a second through to an address outside; the rest is lost.
    pub fn slow(&self, gate: usize, to: Ipv4Addr, kbytes: u32) -> io::Result<()> {
        let name = self.lock().gates[gate].name.clone();
        sh(&format!(
            "ip netns exec {name} nft insert rule inet gate forward ip daddr {to} \
             limit rate over {kbytes} kbytes/second burst 60 kbytes drop"
        ))
    }

    /// What every router saw, for finding out why a row is slow.
    pub fn describe(&self) -> String {
        let spaces: Vec<String> = {
            let w = self.lock();
            (w.gates.iter().map(|g| g.name.clone()))
                .chain(w.hosts.iter().cloned())
                .chain([format!("{}net", self.tag)])
                .collect()
        };
        let look = "ip -br addr; tc -s qdisc show; conntrack -L 2>/dev/null; nft list ruleset; \
            nstat -az 2>/dev/null | grep -E 'Udp.*Err|Retrans|Frag|OutNoRoutes|InDiscards'";
        let mut all = String::new();
        for space in spaces {
            let out = Command::new("ip")
                .args(["netns", "exec", &space, "sh", "-c", look])
                .output();
            let said = out
                .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                .unwrap_or_default();
            all += &format!("===== {space}\n{said}\n");
        }
        all
    }

    /// Every router forgets who was spoken to, as they do after a while of silence.
    pub fn forget(&self) -> io::Result<()> {
        let names: Vec<String> = self.lock().gates.iter().map(|g| g.name.clone()).collect();
        for name in names {
            sh(&format!("ip netns exec {name} conntrack -F 2>/dev/null"))?;
        }
        Ok(())
    }
}

/// Makes a socket inside a namespace. A socket stays on the network it was made on, whoever uses it after.
pub fn socket_in(space: &str) -> io::Result<socket2::Socket> {
    let file = std::fs::File::open(format!("/run/netns/{space}"))?;
    std::thread::spawn(move || {
        rustix::thread::move_into_link_name_space(
            std::os::fd::AsFd::as_fd(&file),
            Some(rustix::thread::LinkNameSpaceType::Network),
        )?;
        let socket = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None)?;
        socket.set_nonblocking(true)?;
        Ok(socket)
    })
    .join()
    .unwrap_or_else(|_| Err(io::Error::other("no socket")))
}
