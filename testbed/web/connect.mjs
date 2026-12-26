// SPDX-License-Identifier: AGPL-3.0-or-later
// Presses through the real Connect page for src/page.rs: the invitation's file with its password, the wait for a yes,
// a film through the page's worker, the page opened again from its own list, and the same invitation as a link.
// PAGE is WittyMediaServer's web/dist-connect, PLAYWRIGHT a folder that has playwright. Says how it went in JSON lines.
import { createRequire } from 'node:module'
import { createServer } from 'node:http'
import { existsSync, readFileSync, statSync } from 'node:fs'
import { extname, join } from 'node:path'

const { PAGE, BROWSER, OUT, PLAYWRIGHT } = process.env
const told = JSON.parse(process.env.TOLD)
const kinds = { '.html': 'text/html', '.js': 'text/javascript', '.css': 'text/css', '.svg': 'image/svg+xml', '.wasm': 'application/wasm', '.json': 'application/json' }
const csp = readFileSync(join(PAGE, '_headers'), 'utf8').match(/Content-Security-Policy: (.*)/)[1]
const site = createServer((q, r) => {
  let file = join(PAGE, decodeURIComponent(q.url.split('?')[0]))
  if (existsSync(file) && statSync(file).isDirectory()) file = join(file, 'index.html')
  if (!existsSync(file)) { r.statusCode = 404; return r.end() }
  r.setHeader('content-security-policy', csp)
  r.setHeader('content-type', kinds[extname(file)] ?? 'application/octet-stream')
  r.end(readFileSync(file))
})
await new Promise((done) => site.listen(0, '127.0.0.1', done))
const at = `http://127.0.0.1:${site.address().port}/`
const say = (what) => console.log(JSON.stringify(what))
const end = { type: 'end', words: '' }
const FILM = 16_000_000
let page, step = 'the browser starts'

// Loads so much of a film, or for so long; says its speed in Mbit/s.
const film = (size, secs = 60) => page.evaluate(async ([size, secs]) => {
  const from = performance.now()
  const said = await fetch('/api/testbed/' + size)
  const reader = said.body.getReader()
  let got = 0
  const gone = () => (performance.now() - from) / 1000
  const told = setInterval(() => console.debug('watch', 'film', gone().toFixed(1), got), 2000)
  for (let x; !(x = await reader.read()).done;) {
    got += x.value.length
    if (gone() > secs) { await reader.cancel(); break }
  }
  clearInterval(told)
  if (said.status !== 200 || (got !== size && gone() < secs)) throw new Error(`${said.status}, ${got} of ${size} bytes`)
  return got * 8 / 1e6 / gone()
}, [size, secs])
const inside = () => page.locator('.cn-strip').waitFor({ timeout: 45_000 })

try {
  const browser = await createRequire(PLAYWRIGHT + '/')('playwright')[BROWSER].launch({ args: BROWSER === 'chromium' ? ['--mute-audio'] : [], firefoxUserPrefs: { 'media.volume_scale': '0' } })
  const fresh = async () => {
    page = await (await browser.newContext()).newPage()
    // With WATCH=1: when each of the browser's connections begins, changes and ends.
    if (process.env.WATCH) await page.addInitScript(() => {
      const Real = RTCPeerConnection; let nth = 0
      const say = (...a) => console.debug('watch', Math.round(performance.now()), ...a)
      window.RTCPeerConnection = class extends Real {
        constructor(...a) {
          super(...a); const n = ++nth; say(n, 'made')
          this.addEventListener('connectionstatechange', () => say(n, this.connectionState))
          this.addEventListener('iceconnectionstatechange', () => say(n, 'ice', this.iceConnectionState))
          this.watched = n
        }
        setRemoteDescription(d) { say(this.watched, 'to', (d.sdp.match(/^(c=.*|a=candidate.*|m=.*)$/gm) ?? []).join(' ').slice(0, 200)); return super.setRemoteDescription(d) }
        createDataChannel(...a) { const c = super.createDataChannel(...a); say(this.watched, 'channel', c.id); c.addEventListener('open', () => say(this.watched, 'channel open', c.id)); return c }
        close() { say(this.watched, 'closed by us'); super.close() }
      }
    })
    if (process.env.WATCH) page.on('console', (m) => { if (m.type() === 'debug' || m.type() === 'log') say({ type: 'page', console: m.text().slice(0, 300) }) })
    page.on('pageerror', (e) => say({ type: 'page', error: e.message }))
    page.on('console', (m) => { if (m.type() === 'error') say({ type: 'page', console: m.text().slice(0, 300) }) })
  }
  await fresh()
  step = 'the file'
  await page.goto(at)
  await page.locator('input[type=file]').setInputFiles({ name: 'Testbed.wittyrelay', mimeType: 'application/octet-stream', buffer: Buffer.from(told.file, 'base64') })
  await page.getByLabel('The file’s password').fill(told.password)
  await page.getByRole('button', { name: 'Open' }).click()
  await page.getByLabel('Remember this server').check()
  let from = performance.now()
  await page.getByRole('button', { name: 'Connect', exact: true }).click()
  step = 'the number'
  await page.getByText(told.number.slice(0, 3) + ' ' + told.number.slice(3)).waitFor({ timeout: 45_000 })
  end.connected = (performance.now() - from) / 1000
  say({ type: 'page', step: 'waits' }); step = 'the yes'
  await inside()
  say({ type: 'page', step: 'inside' }); step = 'the film'
  await film(1_000_000)
  end.picture = (performance.now() - from) / 1000
  end.mbit = await film(FILM, 12)
  end.path = (await page.locator('.cn-strip').innerText()).replace(/\s+/g, ' ').slice(0, 60)
  await page.screenshot({ path: join(OUT, 'page.png') })
  say({ type: 'page', step: 'film done' }); step = 'used before'
  // Firefox gives the first one up when the app, which gets nothing it understands here, loads itself again.
  await page.goto('about:blank').catch(() => page.goto('about:blank'))
  await page.goto(at).catch(() => page.goto(at))
  from = performance.now()
  await page.getByRole('button', { name: 'Connect to Testbed' }).click()
  await inside()
  say({ type: 'page', step: 'inside' })
  await film(1_000_000)
  say({ type: 'page', step: 'again done' })
  const again = (performance.now() - from) / 1000
  step = 'the link'
  await fresh()
  await page.goto(at + '#' + told.link.slice('wittymedia://'.length))
  from = performance.now()
  await page.getByRole('button', { name: 'Connect', exact: true }).click()
  await inside()
  say({ type: 'page', step: 'inside' })
  await film(1_000_000)
  end.words = `${BROWSER}; again ${again.toFixed(1)} s, by its link ${((performance.now() - from) / 1000).toFixed(1)} s`
} catch (e) {
  end.picture = undefined
  end.words = `${BROWSER}, ${step}: ${String(e.message).split('\n')[0]}`
  const seen = await page?.locator('body').innerText().catch(() => '')
  say({ type: 'page', seen: seen?.slice(0, 1500) })
}
say(end)
process.exit(0)
