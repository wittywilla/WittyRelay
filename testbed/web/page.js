// SPDX-License-Identifier: AGPL-3.0-or-later
// What the page does. A is what try.py gives it.
const m=await import('/wittyrelay_browser.js'); await m.default();
const t0=performance.now(), at=()=>Math.round(performance.now()-t0), log=[]; const say=(...a)=>log.push([at(),...a].join(' '))
const bytes=Uint8Array.from(atob(A.file),c=>c.charCodeAt(0));
say('without password', m.read_file(bytes,undefined)); say('wrong', m.read_file(bytes,'no such words here at all'));
const c=JSON.parse(A.link?m.read_link('https://example.org/connect#'+A.link.slice(13)):m.read_file(bytes,A.password)).contents; say('opened', c.server.name, c.addrs.filter(a=>a.includes('webrtc')).join('\n    '));
const seed=crypto.getRandomValues(new Uint8Array(32));
try{ say('enrol', await m.enrol(c.server.id,c.addrs,c.invite.secret,'Chromium',seed)) }catch(e){ say('enrol failed',e.message); return log }
const w=new m.Way(seed);
try{ say('connect', await w.connect(c.server.id,c.addrs)) }catch(e){ say('connect failed',e.message); return log }
const get=async(path,h=[])=>{const a=await w.ask(c.server.id,'GET',path,h,undefined); let n=0,x; let mark=0; while(x=await a.next()){ n+=x.length; if(n>=mark){ console.log(at(),n); mark=n+1e6 } } return [a.status,n]}
if(w.way(c.server.id)!=='introduced') say('over the relay', await get('/big',['range','bytes='+(A.BIG-1e6)+'-']));
try{ await w.meet(c.server.id,c.addrs); say('met', w.way(c.server.id)) }catch(e){ say('meet failed',e.message,w.way(c.server.id)) }
if(w.way(c.server.id)!=='introduced'){ const t=performance.now(); const [s,n]=await get('/big',['range','bytes='+(A.BIG-A.big)+'-']); const d=(performance.now()-t)/1000; say('film',s,n,(n*8/1e6/d).toFixed(0)+' Mbit/s') }
await new Promise(r=>setTimeout(r,1)); say('where', (await w.whereabouts(c.server.id)).length); return log
