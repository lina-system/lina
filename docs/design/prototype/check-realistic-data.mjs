import { readFileSync } from 'node:fs'
import { runInNewContext } from 'node:vm'
import assert from 'node:assert/strict'
import { createHash } from 'node:crypto'
const read = (file) => readFileSync(new URL(file, import.meta.url))
const source = read('data.js').toString()
const { files, articles, results, events, preview } = runInNewContext(
  source + '\n' + read('previews.js') + '\n;({files,articles,results,events,preview})',
)
const used = new Set()
function image(file) {
  assert(/^[\w-]+\.jpg$/.test(file), file)
  const bytes = read(file)
  assert.equal(bytes.readUInt16BE(), 0xffd8)
  const hash = createHash('sha256').update(bytes).digest('hex')
  assert(!used.has(hash), `Duplicate photo ${file}`)
  used.add(hash)
}
function fields(obj, allowed) {
  for (const k of Object.keys(obj)) assert(allowed.split(' ').includes(k), `Unexpected field ${k}`)
}
assert(!/\u2014|\/Users\/|[\w.]+@[\w.]+|<img|<svg|data:image|url\(/i.test(source))
assert(files.length && articles.length && results.length)
assert.deepEqual([...new Set(files.map(f => f.preview))].sort(), ['app', 'grid', 'images', 'page', 'text'])
for (const f of files) {
  fields(f, 'id name type goal a date size run preview versions pin')
  const ext = f.name.includes('.') ? f.name.split('.').at(-1).toLowerCase() : f.type
  const rule = {
    md: ['문서', 'text'],
    txt: ['문서', 'text'],
    csv: ['표', 'grid'],
    pdf: ['PDF', 'page'],
    '웹 앱': ['웹 앱', 'app'],
    '이미지 묶음': ['이미지 묶음', 'images'],
  }[ext]
  assert(rule && rule[0] === f.type && rule[1] === f.preview, f.name)
  assert(f.versions.length >= 2)
  for (const [i, v] of f.versions.entries()) {
    assert(v.trim() && !/\.(jpg|png|svg|webp)|!\[|https?:/i.test(v), f.name)
    const rendered = preview(f, v)
    if (!['images', 'page'].includes(f.preview)) assert(!/<img|<svg|url\(/i.test(rendered), f.name)
    if (f.preview === 'grid')
      assert(
        v.split('\n').length > 1 &&
          v.split('\n').every((x) => x.split(',').length === 3) &&
          rendered.includes('<table>'),
      )
    if (f.preview === 'text') assert(rendered.includes(v.split('\n')[0]))
    if (f.preview === 'page') {
      assert(rendered.includes(`snow${i}.png`))
      const pdf = read(`snow${i}.pdf`)
      const originals = [
        '125585660a223c338859a185bcb3a2d70a57e6fb1f6d6809743e8867f08cd416',
        '592c5d31b3731edcb3f5dcda39cf345c75dc5e565eb6e89e37013c64ac7a6ffd',
      ]
      assert.equal(createHash('sha256').update(pdf).digest('hex'), originals[i], f.name)
      assert(pdf.toString().includes(Buffer.from(v, 'utf16le').swap16().toString('hex')))
      const pages = [
        '26dfeedded066b25fd75a7cbecf87938fb822bc2ce2c27c7512eb58b96df40f8',
        'a2f079dbe2ad375a8850e9daa16d9e7fae6b457d73e8afcb92bd5069415ed072',
      ]
      assert.equal(
        createHash('sha256')
          .update(read(`snow${i}.png`))
          .digest('hex'),
        pages[i],
        f.name,
      )
    }
  }
}
for (const r of results) {
  fields(r, 'a file')
  assert(files[r.file] && files[r.file].a === r.a)
}
for (const a of articles) {
  fields(a, 'id topic source author time min a title why body url hero day saved read note')
  assert(
    a.source &&
      a.author &&
      a.title &&
      a.why &&
      a.body.includes('\n') &&
      a.min > 0 &&
      new URL(a.url).hostname.endsWith('.example'),
  )
  if (a.hero) {
    fields(a.hero, 'file credit')
    assert.equal(a.hero.credit, a.source)
    image(a.hero.file)
  }
}
assert(articles.some((a) => !a.hero))
for (const e of events) if (e.photo) image(e.photo)
console.log(
  `Checked ${files.length} files, ${articles.length} articles, ${results.length} results and ${used.size} photo(s)`,
)
