// SPDX-License-Identifier: AGPL-3.0-or-later
// What the page does in safari.sh. A: {addr, id, bytes}.
const t0 = performance.now(), log = []; const say = (...a) => log.push([Math.round(performance.now() - t0), ...a].join(' '))
say(navigator.userAgent)
const m = await import('/wittyrelay_browser.js'); await m.default(); say('loaded')
for (let round = 1; round <= 3; round++) {
  const w = new m.Way(crypto.getRandomValues(new Uint8Array(32)))
  try { say('round', round, await w.connect(A.id, [A.addr])) } catch (e) { say('connect failed', e.message); continue }
  const get = async n => { const a = await w.ask(A.id, 'GET', '/big?' + n, [], undefined); let got = 0, x; while ((x = await a.next())) got += x.length; return got }
  try {
    say('small', await get(100))
    const t = performance.now(), n = await get(A.bytes), s = (performance.now() - t) / 1000
    say('large', n, 'of', A.bytes, (n * 8 / 1e6 / s).toFixed(0), 'Mbit/s')
    say('eight at once', (await Promise.all(Array.from({ length: 8 }, () => get(2000000)))).join(' '))
    const a = await w.ask(A.id, 'GET', '/big?' + A.bytes, [], undefined); await a.next(); await a.stop(); say('stopped; then', await get(100))
  } catch (e) { say('failed', e.message) }
  w.leave(A.id)
  // The same page after a phone had put it to sleep: left and joined again.
  try { say('again', await w.connect(A.id, [A.addr]), await (async () => { const a = await w.ask(A.id, 'GET', '/big?100', [], undefined); return (await a.next())?.length })()) } catch (e) { say('again failed', e.message) }
  w.leave(A.id)
}
return log
