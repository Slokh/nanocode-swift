import Foundation
import FoundationModels
import NanocodeAppHost
import NanocodeAppleModel

let instructions = "You send notes for the user. Use send_note once with who it is to and the text, then answer in one short sentence."
let question = "Send Sam a note that lunch is at noon."
let useApple = SystemLanguageModel.default.isAvailable && CommandLine.arguments.dropFirst().first != "scripted"
print("apple model availability: \(SystemLanguageModel.default.availability), using \(useApple ? "apple on-device model" : "scripted model")")

final class Host: AppHost, @unchecked Sendable {
  let lock = NSLock()
  var modelCalls = 0
  var approvals: [ApprovalRequest] = []
  var toolRuns: [ToolCall] = []
  var kinds: [String: Int] = [:]
  var finished: [String: String] = [:]
  var failures: [String] = []

  func emit(event: SessionEvent) {
    lock.withLock {
      switch event {
      case .logged(_, _, let kind, _): kinds["logged:" + kind, default: 0] += 1
      case .live(_, _, let kind, _): kinds["live:" + kind, default: 0] += 1
      case .turnFinished(let requestId, let reportJson): finished[requestId] = reportJson
      case .driving: break
      case .failed(let message): failures.append(message)
      }
    }
  }

  func callModel(request: ModelRequest) async throws -> ModelResponse {
    lock.withLock { modelCalls += 1 }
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

  func askApproval(request: ApprovalRequest) async -> ApprovalAnswer {
    lock.withLock { approvals.append(request) }
    print("approval asked: \(request.tool) \(request.argumentsJson)")
    return .allow
  }

  func runTool(call: ToolCall) async throws -> String {
    lock.withLock { toolRuns.append(call) }
    print("tool ran: \(call.name) \(call.inputJson)")
    return #"{"sent":true}"#
  }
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

let host = Host()
let directory = FileManager.default.temporaryDirectory.appendingPathComponent("app-host-\(UUID().uuidString)", isDirectory: true)
let started = Date()
let session = try await startSession(
  settings: AppSettings(
    dataDir: directory.path, sessionId: UUID().uuidString.lowercased(), model: "anthropic/apple-on-device", instructions: instructions,
    tools: [AppTool(
      name: "send_note", description: "Send a note to someone.",
      parametersJson: #"{"type":"object","properties":{"to":{"type":"string"},"text":{"type":"string"}},"required":["to","text"]}"#,
      needsApproval: true)]),
  host: host)
print("session \(session.sessionId()) started in \(Int(Date().timeIntervalSince(started) * 1000)) ms")
let requestID = UUID().uuidString.lowercased()
print("send: \(try await session.send(requestId: requestID, text: question))")
let deadline = Date().addingTimeInterval(180)
var report: String?
while Date() < deadline {
  report = host.lock.withLock { host.finished[requestID] }
  if report != nil { break }
  try await Task.sleep(for: .milliseconds(100))
}
await session.stop()
let (calls, approvals, runs, kinds, failures) = host.lock.withLock { (host.modelCalls, host.approvals.count, host.toolRuns.count, host.kinds, host.failures) }
print("turn report: \(report ?? "none")")
print("model calls \(calls), approvals \(approvals), tool runs \(runs), failures \(failures)")
print("events: \(kinds.sorted { $0.key < $1.key }.map { "\($0.key)=\($0.value)" }.joined(separator: " "))")
print("turn took \(Int(Date().timeIntervalSince(started) * 1000)) ms")
guard report != nil, failures.isEmpty, approvals == 1, runs == 1, calls >= 2 else {
  print("FAILED")
  exit(1)
}
print("OK")
exit(0)
