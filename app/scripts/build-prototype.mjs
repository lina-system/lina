import { mkdirSync, readFileSync, writeFileSync } from 'node:fs'
import { fileURLToPath } from 'node:url'

const source = new URL('../../docs/design/prototype/', import.meta.url)
const read = (file) => readFileSync(new URL(file, source), 'utf8')
const types = { jpg: 'image/jpeg', png: 'image/png', pdf: 'application/pdf' }

// Only fixture media belongs in the demo. Keep the app and its credentials out of this build.
const media = ['studio.jpg', 'snow0.pdf', 'snow1.pdf', 'snow0.png', 'snow1.png'].map((name) => {
  const type = types[name.split('.').at(-1)]
  const data = readFileSync(new URL(name, source)).toString('base64')
  return [name, type, data]
})
const bootstrap = `<script>
  globalThis.demoAssets = new Map(${JSON.stringify(media)}.map(([name,type,data]) => {
    const bytes = Uint8Array.from(atob(data), c => c.charCodeAt(0))
    return [name, URL.createObjectURL(new Blob([bytes], {type}))]
  }))
</script>`
const html = read('index.html')
  .replace(
    /<link( id="tokens")? rel="stylesheet" href="([\w.-]+)" \/>/g,
    (_, id, file) => `<style${id ?? ''}>${read(file)}</style>`,
  )
  .replace(
    /<script src="([\w.-]+)"><\/script>/g,
    (_, file) => `<script>${read(file).replaceAll('</script', '<\\/script')}</script>`,
  )
  .replace('<div id="app">', () => bootstrap + '\n  <div id="app">')
if (/<(?:script|link) [^>]*(?:src|href)=/.test(html)) throw new Error('Unbundled prototype resource')
if (process.argv.includes('--stdout')) process.stdout.write(html)
else {
  const dir = new URL('../dist-prototype/', import.meta.url)
  mkdirSync(dir, { recursive: true })
  writeFileSync(new URL('index.html', dir), html)
  console.log(`Built ${fileURLToPath(dir)}index.html (${Buffer.byteLength(html)} bytes)`)
}
