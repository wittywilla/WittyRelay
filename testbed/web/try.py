#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-or-later
"""A real browser reaches a server from a web page: a relay, a server behind one router and Chromium behind another,
all in namespaces of their own on one Linux computer. Counts what goes through the relay.

    export RELAY=target/release/wittyrelay PAGE=<folder build.sh wrote> OUT=/tmp/out CHROME=<chromium>
    export HOME_TRY=<server>/target/release/examples/p2p-home HELPER=<server>/target/release/wittymediaserver-connect
    unshare -Urnmp --fork --mount-proc --kill-child python3 testbed/web/try.py [public] [strict] [ms=20] [rate=50mbit]
        [loss=0.1%] [big=30000000] [link]

link: comes in with an invitation link instead of a file. public: a relay for everybody, which only introduces. strict: routers that give every connection another port, so that no
straight way exists. ms, rate, loss: of each router's line, each way.
"""
import subprocess as sp, json, time, os, sys, threading, queue, shutil
R,HOME,HELPER,PAGE,O=(os.path.abspath(os.environ[n]) for n in ("RELAY","HOME_TRY","HELPER","PAGE","OUT")); HERE=os.path.dirname(os.path.abspath(__file__))
os.environ["PATH"]+=":/usr/sbin:/sbin"
rate=next(("rate "+a[5:]+" limit 6000" for a in sys.argv if a.startswith("rate=")),"limit 100000")+next((" loss "+a[5:] for a in sys.argv if a.startswith("loss=")),""); public="public" in sys.argv; strict="strict" in sys.argv; delay=next((a for a in sys.argv if a.startswith("ms=")),"ms=0")[3:]; big=int(next((a for a in sys.argv if a.startswith("big=")),"big=100000000")[4:])
sh=lambda c,**k: sp.run(c,shell=True,check=True,**k)
kids={}
def ns(n): kids[n]=sp.Popen(["unshare","-n","sleep","900"]); 
for n in "ArBb": ns(n)
time.sleep(.5)
en=lambda n:f"nsenter -t {kids[n].pid} -n "
sh("ip link set lo up; ip link add net0 type bridge; ip link set net0 up; ip addr add 11.0.0.1/24 dev net0")
def wire(n,ip):
    sh(f"ip link add v{n} type veth peer name wan netns {kids[n].pid}; ip link set v{n} master net0; ip link set v{n} up")
    sh(en(n)+f"sh -c 'ip link set lo up; ip addr add {ip}/24 dev wan; ip link set wan up; ip route add default via 11.0.0.1; sysctl -qw net.ipv4.ip_forward=1; nft add table ip n; nft add chain ip n post {{ type nat hook postrouting priority 100 \\; }}; nft add rule ip n post oifname wan masquerade {'random' if strict else ''}; nft add chain ip n fw {{ type filter hook forward priority 0 \\; }}; nft add rule ip n fw iifname wan ct state new drop; nft add chain ip n inp {{ type filter hook input priority 0 \\; }}; nft add rule ip n inp iifname wan ct state new drop'")
    if delay!="0": sh(en(n)+f"tc qdisc add dev wan root netem delay {delay}ms {rate}"); sh(f"tc qdisc add dev v{n} root netem delay {delay}ms {rate}")
def host(r,h,net):
    sh(f"nsenter -t {kids[r].pid} -n ip link add lan type veth peer name eth netns {kids[h].pid}")
    sh(en(r)+f"sh -c 'ip addr add {net}.1/24 dev lan; ip link set lan up'"); sh(en(h)+f"sh -c 'ip link set lo up; ip addr add {net}.10/24 dev eth; ip link set eth up; ip route add default via {net}.1'")
wire("A","11.0.0.2"); wire("B","11.0.0.3"); host("A","r","192.168.1"); host("B","b","192.168.2")
sh("nft add table ip c; nft add chain ip c i '{ type filter hook input priority 0 ; }'; nft add chain ip c o '{ type filter hook output priority 0 ; }'; nft add rule ip c i ip saddr 11.0.0.3 counter; nft add rule ip c o ip daddr 11.0.0.3 counter")
def count(): 
    j=json.loads(sp.check_output("nft -j list table ip c",shell=True)); return [e["counter"]["bytes"] for x in j["nftables"] if "rule" in x for e in x["rule"]["expr"] if "counter" in e]
d=O+"/try"; shutil.rmtree(d,ignore_errors=True); os.makedirs(d+"/r")
env={**os.environ,"WITTYRELAY_DATA_DIR":d+"/r","WITTYRELAY_PORT":"18441","WITTYRELAY_HTTP":"127.0.0.1:18442","WITTYRELAY_STATE":"127.0.0.1:18443","WITTYRELAY_ADMIN":"127.0.0.1:18444","WITTYRELAY_ALLOW_PRIVATE":"1","WITTYRELAY_KBPS":"0","WITTYRELAY_TOTAL_KBPS":"0"}
r=sp.Popen([R],env=env,stdout=open(d+"/rlog","w"),stderr=sp.STDOUT); time.sleep(2.5)
code=sp.run([R,"code"],env=env,text=True,capture_output=True).stdout; code=next(w for w in code.split() if w.startswith("wittyrelay:"))
if public:
    x=sp.run([R,"public"],env=env,text=True,capture_output=True,input="Example relay\nrelay@example.com\n11.0.0.1\nlong enough words\n"); print(x.stdout[-300:],x.stderr[-300:])
    out=sp.run([R,"public"],env=env,text=True,capture_output=True).stdout; code=next(w for w in out.split() if w.startswith("wittyrelay:")); print("relay for everybody")
h=sp.Popen(en("r").split()+[HOME,d+"/h",HELPER,code],stdin=sp.PIPE,stdout=sp.PIPE,stderr=open(d+"/herr","w"),text=True,bufsize=1); q=queue.Queue()
threading.Thread(target=lambda:[q.put(l) for l in h.stdout],daemon=True).start()
def ask(t,w):
    h.stdin.write(t+"\n"); h.stdin.flush()
    while True:
        l=q.get(timeout=30)
        if l.startswith(w+" "): rest=l.split(" ",1)[1].strip(); return rest if w=="invite" else json.loads(rest)
try:
    for i in range(40):
        time.sleep(1); s=ask("status","status")
        if s["relays"]==["ok"]: break
    print("server:",s["relays"],s["verdict"],"after",i+1,"s"); time.sleep(3)
    f=ask("file open","file"); link=ask("invite","invite") if "link" in sys.argv else ""; a=count()
    x=sp.run(en("b").split()+[os.environ.get("NODE","node"),HERE+"/browser.mjs",PAGE,HERE+"/page.js"],env={**os.environ,"ARGS":json.dumps({"link":link,"file":f["file"],"password":f["password"],"big":big,"BIG":200<<20}),"T":"40"},text=True,capture_output=True)
    b=count(); 
    try: print("\n".join(json.loads(x.stdout[x.stdout.index("["):])))
    except Exception: print(x.stdout[-3000:],x.stderr[-500:])
    print("through the relay, from and to the browser:",b[0]-a[0],b[1]-a[1],"bytes")
    s=ask("status","status"); print(s["devices"])
finally:
    for p in [h,r,*kids.values()]: p.kill()
    print(open(d+"/rlog").read()[-600:] if "v" in sys.argv else "", open(d+"/herr").read()[-600:])
