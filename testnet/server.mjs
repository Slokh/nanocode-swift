import http from 'node:http'
import { Mppx, NodeListener, Request as Incoming, tempo, Transport } from 'mppx/server'
import { privateKeyToAccount } from 'viem/accounts'

const account = privateKeyToAccount(process.env.SERVER_KEY)

const mppx = Mppx.create({
  methods: [tempo({ account, recipient: account.address, testnet: true })],
  secretKey: process.env.MPP_SECRET_KEY,
  realm: 'testnet-check',
})

const tools = Mppx.create({
  methods: [tempo({ account, recipient: account.address, testnet: true })],
  secretKey: process.env.MPP_SECRET_KEY,
  realm: 'testnet-check',
  transport: Transport.mcp(),
})
const toolCharge = tools.charge({ amount: '0.002', description: 'testnet tool' })

const mcp = async (message) => {
  const result = await toolCharge(message)
  const reply =
    result.status === 402
      ? result.challenge
      : result.withReceipt({ jsonrpc: '2.0', id: message.id, result: { content: [{ type: 'text', text: 'tool ok' }] } })
  return reply
}

const stream = mppx.tempo.session({ amount: '0.001', unitType: 'request', suggestedDeposit: '0.2', sse: true })

const charge = mppx.charge({ amount: '0.01', description: 'testnet check' })
const session = mppx.tempo.session({ amount: '0.001', unitType: 'request', suggestedDeposit: '0.2' })

const handler = async (request) => {
  const path = new URL(request.url).pathname
  if (path.endsWith('/stream')) {
    const response = await stream(request)
    if (response.status === 402) return response.challenge
    return response.withReceipt(async function* () {
      yield 'event: message\ndata: {"delta":"one"}\n\n'
      yield 'event: message\ndata: {"delta":"two"}\n\n'
    })
  }
  const paid = path.endsWith('/session') ? session : charge
  const response = await paid(request)
  if (response.status === 402) return response.challenge
  return response.withReceipt(Response.json({ id: 'resp_test', output: [] }))
}

http
  .createServer(async (req, res) => {
    try {
      if (req.url.endsWith('/mcp')) {
        const chunks = []
        for await (const chunk of req) chunks.push(chunk)
        const reply = await mcp(JSON.parse(Buffer.concat(chunks).toString()))
        console.log(req.method, req.url, reply.error ? 'payment required' : 'paid')
        res.setHeader('content-type', 'application/json')
        res.end(JSON.stringify(reply))
        return
      }
      const request = Incoming.fromNodeListener(req, res)
      await Incoming.waitForBody(request)
      const response = await handler(request)
      console.log(req.method, req.url, response.status)
      await NodeListener.sendResponse(res, response)
    } catch (error) {
      console.error(error)
      res.statusCode = 500
      res.end(String(error))
    }
  })
  .listen(8402, '127.0.0.1', () => console.log('listening on 8402'))
