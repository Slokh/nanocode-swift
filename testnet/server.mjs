import http from 'node:http'
import { Mppx, NodeListener, Request as Incoming, tempo } from 'mppx/server'
import { privateKeyToAccount } from 'viem/accounts'

const account = privateKeyToAccount(process.env.SERVER_KEY)

const mppx = Mppx.create({
  methods: [tempo({ account, recipient: account.address, testnet: true })],
  secretKey: process.env.MPP_SECRET_KEY,
  realm: 'testnet-check',
})

const charge = mppx.charge({ amount: '0.01', description: 'testnet check' })
const session = mppx.tempo.session({ amount: '0.001', unitType: 'request', suggestedDeposit: '0.2' })

const handler = async (request) => {
  const paid = new URL(request.url).pathname.endsWith('/session') ? session : charge
  const response = await paid(request)
  if (response.status === 402) return response.challenge
  return response.withReceipt(Response.json({ id: 'resp_test', output: [] }))
}

http
  .createServer(async (req, res) => {
    try {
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
