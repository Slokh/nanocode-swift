#if canImport(FoundationModels)
import Foundation
import os
import FoundationModels
import Nanocode

public struct AppleModelTool: Sendable {
  public let name: String
  public let description: String
  public let fields: [String]

  public init(name: String, description: String, fields: [String]) {
    self.name = name
    self.description = description
    self.fields = fields
  }
}

public struct AppleModelMove: Sendable {
  public let tool: String?
  public let input: [String: String]
  public let text: String
}

public struct AppleModelUsage: Sendable {
  public var seconds = 0.0
  public var calls = 0
  public var largestPromptCharacters = 0
}

@available(macOS 26.0, iOS 26.0, *)
public final class AppleOnDeviceModel: Sendable {
  let state = OSAllocatedUnfairLock(initialState: AppleModelUsage())

  public init() {}

  public static var isAvailable: Bool { SystemLanguageModel.default.isAvailable }

  public var usage: AppleModelUsage { state.withLock { $0 } }

  public func answer(_ request: ModelRequest) async throws -> ModelResponse {
    guard let body = try JSONSerialization.jsonObject(with: Data(request.body.utf8)) as? [String: Any] else {
      return ModelResponse(status: 400, body: #"{"type":"error","error":{"type":"invalid_request_error","message":"unreadable request"}}"#)
    }
    let answered = ((body["messages"] as? [[String: Any]])?.last?["content"] as? [[String: Any]] ?? []).contains { $0["type"] as? String == "tool_result" }
    let tools = answered ? [] : Self.tools(body["tools"])
    let instructions = Self.system(body["system"]) + "\n\nReply with one move. To use a tool, set tool to its name and fill in what it takes. To reply, set tool to \"answer\" and write the reply in text."
    let prompt = Self.transcript(body["messages"])
    let started = Date()
    let move: AppleModelMove
    do {
      move = try await Self.move(instructions: instructions, prompt: prompt, tools: tools)
    } catch {
      return ModelResponse(status: 400, body: Self.error(String(describing: error)))
    }
    let characters = instructions.count + prompt.count
    state.withLock {
      $0.seconds += Date().timeIntervalSince(started)
      $0.calls += 1
      $0.largestPromptCharacters = max($0.largestPromptCharacters, characters)
    }
    return ModelResponse(headers: ["content-type": "text/event-stream"], body: Self.stream(move))
  }

  public static func move(instructions: String, prompt: String, tools: [AppleModelTool]) async throws -> AppleModelMove {
    let session = LanguageModelSession(instructions: instructions)
    var seen = Set<String>()
    let fields = tools.flatMap(\.fields).filter { seen.insert($0).inserted && $0 != "tool" && $0 != "text" }
    var properties = [DynamicGenerationSchema.Property(name: "tool", schema: DynamicGenerationSchema(name: "Tool", anyOf: tools.map(\.name) + ["answer"]))]
    properties += fields.map { DynamicGenerationSchema.Property(name: $0, schema: DynamicGenerationSchema(type: String.self), isOptional: true) }
    properties.append(DynamicGenerationSchema.Property(name: "text", schema: DynamicGenerationSchema(type: String.self), isOptional: true))
    let schema = try GenerationSchema(root: DynamicGenerationSchema(name: "Move", properties: properties), dependencies: [])
    let content = try await session.respond(to: prompt, schema: schema, options: GenerationOptions(temperature: 0, maximumResponseTokens: 300)).content
    let chosen = (try? content.value(String.self, forProperty: "tool")) ?? "answer"
    let text = (try? content.value(String.self, forProperty: "text")) ?? ""
    guard let tool = tools.first(where: { $0.name == chosen }) else { return AppleModelMove(tool: nil, input: [:], text: text) }
    var input: [String: String] = [:]
    for field in tool.fields { input[field] = (try? content.value(String.self, forProperty: field)) ?? "" }
    return AppleModelMove(tool: tool.name, input: input, text: text)
  }

  static func tools(_ value: Any?) -> [AppleModelTool] {
    (value as? [[String: Any]] ?? []).compactMap { tool in
      guard let name = tool["name"] as? String else { return nil }
      let properties = (tool["input_schema"] as? [String: Any])?["properties"] as? [String: Any] ?? [:]
      return AppleModelTool(name: name, description: tool["description"] as? String ?? "", fields: properties.keys.sorted())
    }
  }

  static func system(_ value: Any?) -> String {
    if let text = value as? String { return text }
    return (value as? [[String: Any]] ?? []).compactMap { $0["text"] as? String }.joined(separator: "\n")
  }

  static func transcript(_ value: Any?) -> String {
    var lines: [String] = []
    for message in value as? [[String: Any]] ?? [] {
      let role = message["role"] as? String ?? "user"
      if let text = message["content"] as? String {
        lines.append(role == "user" ? "User: \(text)" : "You: \(text)")
        continue
      }
      for block in message["content"] as? [[String: Any]] ?? [] {
        switch block["type"] as? String {
        case "text": lines.append(role == "user" ? "User: \(block["text"] as? String ?? "")" : "You: \(block["text"] as? String ?? "")")
        case "tool_use":
          let input = (try? JSONSerialization.data(withJSONObject: block["input"] ?? [:], options: .sortedKeys)).flatMap { String(data: $0, encoding: .utf8) } ?? "{}"
          lines.append("You used \(block["name"] as? String ?? "a tool") with \(input).")
        case "tool_result":
          let content: String
          if let text = block["content"] as? String {
            content = text
          } else {
            content = (block["content"] as? [[String: Any]] ?? []).compactMap { $0["text"] as? String }.joined(separator: "\n")
          }
          lines.append("The tool said: \(content)")
        default: break
        }
      }
    }
    return lines.joined(separator: "\n")
  }

  static func error(_ message: String) -> String {
    let object: [String: Any] = ["type": "error", "error": ["type": "invalid_request_error", "message": message]]
    return String(data: try! JSONSerialization.data(withJSONObject: object), encoding: .utf8)!
  }

  static func stream(_ move: AppleModelMove) -> String {
    var events: [[String: Any]] = [
      ["type": "message_start", "message": ["id": "msg_on_device", "type": "message", "role": "assistant", "model": "on-device", "content": [], "usage": ["input_tokens": 0, "output_tokens": 0]]],
    ]
    if let tool = move.tool {
      let input = String(data: try! JSONSerialization.data(withJSONObject: move.input, options: .sortedKeys), encoding: .utf8)!
      events += [
        ["type": "content_block_start", "index": 0, "content_block": ["type": "tool_use", "id": "toolu_\(UUID().uuidString.prefix(8))", "name": tool, "input": [:]]],
        ["type": "content_block_delta", "index": 0, "delta": ["type": "input_json_delta", "partial_json": input]],
        ["type": "content_block_stop", "index": 0],
        ["type": "message_delta", "delta": ["stop_reason": "tool_use"], "usage": ["output_tokens": 0]],
      ]
    } else {
      events += [
        ["type": "content_block_start", "index": 0, "content_block": ["type": "text", "text": ""]],
        ["type": "content_block_delta", "index": 0, "delta": ["type": "text_delta", "text": move.text]],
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
}
#endif
