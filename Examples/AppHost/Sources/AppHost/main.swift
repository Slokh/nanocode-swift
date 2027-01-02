import Foundation
import FoundationModels
import Nanocode
import NanocodeAppleModel

let instructions = "You send notes for the user. Use send_note once with who it is to and the text, then answer in one short sentence."
let question = "Send Sam a note that lunch is at noon."
let useApple = SystemLanguageModel.default.isAvailable && CommandLine.arguments.dropFirst().first != "scripted"
print("apple model availability: \(SystemLanguageModel.default.availability), using \(useApple ? "apple on-device model" : "scripted model")")

final class Tally: @unchecked Sendable {
  let lock = NSLock()
  var modelCalls = 0
  var approvals: [ApprovalRequest] = []
  var toolRuns: [ToolCall] = []
  var failures: [String] = []
}

func answer(_ request: ModelRequest) async throws -> ModelResponse {
  tally.lock.withLock { tally.modelCalls += 1 }
  let body = (try JSONSerialization.jsonObject(with: Data(request.body.utf8)) as? [String: Any]) ?? [:]
  let messages = body["messages"] as? [[String: Any]] ?? []
  let answered = ((messages.last?["content"] as? [[String: Any]]) ?? []).contains { $0["type"] as? String == "tool_result" }
  let move: (tool: String?, input: [String: String], text: String)
  if useApple {
    let tools = answered ? [] : [AppleModelTool(name: "send_note", description: "Send a note.", fields: ["text", "to"])]
    let chosen = try await AppleOnDeviceModel.move(instructions: instructions + "\n\nReply with one move. To use a tool, set tool to its name and fill in what it takes. To reply, set tool to \"answer\" and write the reply in text.", prompt: transcript(messages), tools: tools)
    move = (chosen.tool, chosen.input, chosen.text)
  } else if answered {
    move = (nil, [:], "I sent Sam the note.")
  } else {
    move = ("send_note", ["to": "Sam", "text": "Lunch is at noon."], "")
  }
  return ModelResponse(status: 200, headers: ["content-type": "text/event-stream"], body: stream(tool: move.tool, input: move.input, text: move.text))
}

func transcript(_ messages: [[String: Any]]) -> String {
  var lines: [String] = []
  for message in messages {
    let speaker = message["role"] as? String == "assistant" ? "You" : "User"
    if let text = message["content"] as? String {
      lines.append("\(speaker): \(text)")
      continue
    }
    for block in message["content"] as? [[String: Any]] ?? [] {
      switch block["type"] as? String {
      case "text": lines.append("\(speaker): \(block["text"] as? String ?? "")")
      case "tool_use": lines.append("You used \(block["name"] as? String ?? "a tool").")
      case "tool_result":
        let content = (block["content"] as? String) ?? ((block["content"] as? [[String: Any]]) ?? []).compactMap { $0["text"] as? String }.joined(separator: "\n")
        lines.append("The tool said: \(content)")
      default: break
      }
    }
  }
  return lines.joined(separator: "\n")
}

func stream(tool: String?, input: [String: String], text: String) -> String {
  var events: [[String: Any]] = [
    ["type": "message_start", "message": ["id": "msg_app", "type": "message", "role": "assistant", "model": "app", "content": [], "usage": ["input_tokens": 0, "output_tokens": 0]]],
  ]
  if let tool {
    let json = String(data: try! JSONSerialization.data(withJSONObject: input, options: .sortedKeys), encoding: .utf8)!
    events += [
      ["type": "content_block_start", "index": 0, "content_block": ["type": "tool_use", "id": "toolu_\(UUID().uuidString.prefix(8))", "name": tool, "input": [:]]],
      ["type": "content_block_delta", "index": 0, "delta": ["type": "input_json_delta", "partial_json": json]],
      ["type": "content_block_stop", "index": 0],
      ["type": "message_delta", "delta": ["stop_reason": "tool_use"], "usage": ["output_tokens": 0]],
    ]
  } else {
    events += [
      ["type": "content_block_start", "index": 0, "content_block": ["type": "text", "text": ""]],
      ["type": "content_block_delta", "index": 0, "delta": ["type": "text_delta", "text": text]],
      ["type": "content_block_stop", "index": 0],
      ["type": "message_delta", "delta": ["stop_reason": "end_turn"], "usage": ["output_tokens": 0]],
    ]
  }
  events.append(["type": "message_stop"])
  return events.map { event in
    let data = String(data: try! JSONSerialization.data(withJSONObject: event), encoding: .utf8)!
    return "event: \(event["type"] as! String)\ndata: \(data)\n\n"
  }.joined()
}

let tally = Tally()
let directory = FileManager.default.temporaryDirectory.appendingPathComponent("app-host-\(UUID().uuidString)", isDirectory: true)
let started = Date()
let runtime = try NanocodeRuntime(dataDirectory: directory)
runtime.setModel { try await answer($0) }
runtime.setApprovalHandler { request in
  tally.lock.withLock { tally.approvals.append(request) }
  print("approval asked: \(request.tool) \(request.arguments)")
  return .allow
}
let sendNote = HostTool(
  name: "send_note", description: "Send a note to someone.",
  parameters: ["type": "object", "properties": ["to": ["type": "string"], "text": ["type": "string"]], "required": ["to", "text"]],
  needsApproval: true
) { call in
  tally.lock.withLock { tally.toolRuns.append(call) }
  print("tool ran: \(call.name) \(call.input)")
  return .json(["sent": true])
}
runtime.register([sendNote])
let session = try await runtime.open(SessionConfiguration(
  provider: .pi, model: "anthropic/apple-on-device", instructions: instructions, authentication: .host,
  subagents: false, workspaceTools: .none, tools: [sendNote], webSearch: false, environment: nil))
print("session \(session.id) opened in \(Int(Date().timeIntervalSince(started) * 1000)) ms")
let requestID = Identifier.uuidv7()
let events = session.events
try await session.submit(question, requestID: requestID)
let watch = Task { () -> TurnReport? in
  for await event in events {
    if case .turn(let json) = event {
      let turn = TurnReport(json)
      if turn.requestID == requestID || turn.requestID.isEmpty { return turn }
    }
    if case .failure(let error) = event { tally.lock.withLock { tally.failures.append(error) } }
  }
  return nil
}
let timeout = Task {
  try await Task.sleep(for: .seconds(180))
  watch.cancel()
}
let report = await watch.value
timeout.cancel()
try await session.close()
let (calls, approvals, runs, failures) = tally.lock.withLock { (tally.modelCalls, tally.approvals.count, tally.toolRuns.count, tally.failures) }
print("turn report: \(report.map { "\($0.status) \($0.message ?? $0.error ?? "")" } ?? "none")")
print("model calls \(calls), approvals \(approvals), tool runs \(runs), failures \(failures)")
print("turn took \(Int(Date().timeIntervalSince(started) * 1000)) ms")
guard let report, report.error == nil, failures.isEmpty, approvals == 1, runs == 1, calls >= 2 else {
  print("FAILED")
  exit(1)
}
print("OK")
exit(0)
