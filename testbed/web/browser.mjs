// SPDX-License-Identifier: AGPL-3.0-or-later
// node web1.mjs <page folder> <expression file> [chromium|firefox]: opens the page in a headless browser, runs the script, prints what it returns
import { spawn } from 'node:child_process'; import { readFileSync, mkdtempSync } from 'node:fs'; import http from 'node:http'
const [,, dir, js]=process.argv
const type={js:'text/javascript',wasm:'application/wasm',html:'text/html'}
const srv=http.createServer((q,r)=>{ const p=q.url==='/'?'':q.url.split('?')[0]; if(!p){r.setHeader('content-type','text/html');return r.end('<!doctype html><title>t</title>')} try{const b=readFileSync(dir+p);r.setHeader('content-type',type[p.split('.').pop()]||'application/octet-stream');r.end(b)}catch{r.statusCode=404;r.end()} }).listen(8099,'127.0.0.1')
const prof=mkdtempSync('/tmp/web1-')
const exe=process.env.CHROME||(process.env.HOME+'/.cache/ms-playwright/chromium_headless_shell-1260/chrome-headless-shell-linux64/chrome-headless-shell')
const ch=spawn(exe,['--headless=new','--no-sandbox','--mute-audio','--no-first-run','--disable-gpu',`--user-data-dir=${prof}`,'--remote-debugging-port=18131','about:blank'],{stdio:['ignore','ignore',process.env.V?'inherit':'ignore']})
const stop=c=>{ch.kill();srv.close();process.exit(c)}; setTimeout(()=>{console.log('time up');stop(1)},+(process.env.T||60)*1000)
let v; for(let i=0;i<80&&!v;i++){ try{ v=(await(await fetch(`http://127.0.0.1:18131/json`)).json()).find(t=>t.type==='page') }catch{ await new Promise(r=>setTimeout(r,250)) } }
const ws=new WebSocket(v.webSocketDebuggerUrl); await new Promise(r=>ws.onopen=r); let n=0; const w=new Map()
ws.onmessage=m=>{const d=JSON.parse(m.data); if(d.id){w.get(d.id)?.(d.result||d.error);w.delete(d.id)} else if(d.method==='Runtime.exceptionThrown') console.log('EXC',d.params.exceptionDetails.exception?.description||d.params.exceptionDetails.text); else if(d.method==='Runtime.consoleAPICalled') console.log('LOG',...d.params.args.map(a=>a.value??a.description))}
const s=(method,params={})=>new Promise(r=>{const id=++n;w.set(id,r);ws.send(JSON.stringify({id,method,params}))})
await s('Page.enable');await s('Runtime.enable'); await s('Page.navigate',{url:'http://127.0.0.1:8099/'}); await new Promise(r=>setTimeout(r,600))
const args=process.env.ARGS||'null'
const r=await s('Runtime.evaluate',{expression:`(async(A)=>{${readFileSync(js,'utf8')}\n})(${args})`,awaitPromise:true,returnByValue:true})
console.log(r.exceptionDetails?'FAILED '+(r.exceptionDetails.exception?.description||''):JSON.stringify(r.result.value,null,1)); stop(r.exceptionDetails?1:0)
