import http from 'node:http'
import { Mppx, tempo } from 'mppx/server'

const recipient = process.env.RECIPIENT
const mppx = Mppx.create({
  methods: [tempo.charge({ recipient, testnet: true })],
  secretKey: process.env.MPP_SECRET_KEY,
  realm: 'testnet-check',
})

const handler = async (request) => {
  const response = await mppx.charge({ amount: '0.01', description: 'testnet check' })(request)
  if (response.status === 402) return response.challenge
  return response.withReceipt(Response.json({ id: 'resp_test', output: [] }))
}

http
  .createServer(Mppx.toNodeListener(handler))
  .listen(8402, '127.0.0.1', () => console.log('listening on 8402'))
