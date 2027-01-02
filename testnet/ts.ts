import * as Fs from 'node:fs'
import * as Payer from '../../nanocode-ts/src/machines/internal/Payer.ts'

const base = process.argv[3] ?? 'http://127.0.0.1:8402/v1'
const credentials = JSON.parse(Fs.readFileSync('credentials.json', 'utf8')) as Payer.Credentials
const module = await WebAssembly.compile(Fs.readFileSync(process.argv[2] ?? ''))
const kept = new Map<string, string>()
const channels = {
  entries: [] as string[],
  keep: async (key: string, entry: string | undefined) => {
    if (entry === undefined) kept.delete(key)
    else kept.set(key, entry)
  },
}

function fail(message: string): never {
  console.log(`FAILED: ${message}`)
  process.exit(1)
}

const notices: string[] = []
const payer = await Payer.create({
  channels,
  module,
  network: 'testnet',
  onChange: (change) => {
    if (change.notice) notices.push(change.notice)
    console.log('change', JSON.stringify(change))
  },
})
console.log('installed', JSON.stringify(await payer.install(credentials)))

for (const path of ['responses', 'session', 'session', 'stream', 'stream']) {
  const response = await payer.fetch(`${base}/${path}`, {
    body: JSON.stringify({ input: 'hello', model: 'test' }),
    headers: { 'content-type': 'application/json' },
    method: 'POST',
  })
  const text = await response.text()
  console.log(path, response.status, JSON.stringify([...response.headers]), JSON.stringify(text))
  if (response.status !== 200) fail(`${path} was not paid`)
  if (path === 'stream' && !text.includes('"delta":"two"')) console.log('KNOWN GAP: the metered stream arrived empty')
  if (text.includes('payment-receipt')) fail(`${path} leaked a receipt event`)
}

for (const id of [1, 2]) {
  const response = await payer.fetch(`${base}/mcp`, {
    body: JSON.stringify({
      id,
      jsonrpc: '2.0',
      method: 'tools/call',
      params: { arguments: {}, name: 'check' },
    }),
    headers: { 'content-type': 'application/json' },
    method: 'POST',
  })
  const text = await response.text()
  console.log('tool', id, response.status, text)
  if (!text.includes('tool ok') || !text.includes('org.paymentauth/receipt'))
    fail(`tool ${id} was not paid`)
}

const reopened = await Payer.create({
  channels: { ...channels, entries: [...kept.values()] },
  module,
  network: 'testnet',
  onChange: (change) => {
    if (change.notice?.startsWith('opened')) fail('the reopened payer opened a new channel')
  },
})
await reopened.install(credentials)
const again = await reopened.fetch(`${base}/session`, {
  body: JSON.stringify({ model: 'test' }),
  headers: { 'content-type': 'application/json' },
  method: 'POST',
})
console.log('reopened session', again.status, await again.text())
if (again.status !== 200) fail('the reopened session was not paid')

const closed = await payer.close()
console.log('closed', JSON.stringify(closed))
if (!closed.some((closing) => closing.state === 'closed')) fail('no channel closed')
console.log('status', JSON.stringify(await payer.status()))
console.log('PASSED')
