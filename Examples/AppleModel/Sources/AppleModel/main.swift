import Darwin
import Foundation
import FoundationModels
import Nanocode

func footprint() -> Double {
  var info = task_vm_info_data_t()
  var count = mach_msg_type_number_t(MemoryLayout<task_vm_info_data_t>.size / MemoryLayout<integer_t>.size)
  let result = withUnsafeMutablePointer(to: &info) {
    $0.withMemoryRebound(to: integer_t.self, capacity: Int(count)) { task_info(mach_task_self_, task_flavor_t(TASK_VM_INFO), $0, &count) }
  }
  return result == KERN_SUCCESS ? Double(info.phys_footprint) / 1_048_576 : -1
}

func ms(_ since: Date) -> Int { Int(Date().timeIntervalSince(since) * 1000) }

let arguments = Array(CommandLine.arguments.dropFirst())
let mode = arguments.first ?? "both"
let runs = arguments.count > 1 ? Int(arguments[1]) ?? 3 : 3
let instructions = "You find out what kind of public place something is. Use lookup_place once with the name and city, then answer in one short sentence."
let question = "What kind of place is Joe's Pizza in New York?"
let lookupSaid = "Joe's Pizza: pizzeria in Greenwich Village, New York, serving New York style slices since 1975."
let lookupFields = ["city", "name"]
print("availability: \(SystemLanguageModel.default.availability)")
print("footprint at start: \(String(format: "%.1f", footprint())) MB")

if mode == "direct" || mode == "both" {
  for run in 1...runs {
    let started = Date()
    var modelSeconds = 0.0
    var said: [String] = []
    var answer = ""
    var used: [String: String] = [:]
    for _ in 0..<4 {
      let prompt = ([question] + said).joined(separator: "\n")
      let moveStarted = Date()
      let move = try await OnDeviceModel.move(instructions: instructions, prompt: prompt, tools: said.isEmpty ? [OnDeviceTool(name: "lookup_place", description: "", fields: lookupFields)] : [])
      modelSeconds += Date().timeIntervalSince(moveStarted)
      if move.tool == "lookup_place" {
        used = move.input
        said.append("You used lookup_place with \(move.input). It said: \(lookupSaid)")
      } else {
        answer = move.text
        break
      }
    }
    print("direct run \(run): total \(ms(started)) ms, model \(Int(modelSeconds * 1000)) ms, overhead \(ms(started) - Int(modelSeconds * 1000)) ms, tool input \(used), answer: \(answer)")
  }
  print("footprint after direct: \(String(format: "%.1f", footprint())) MB")
}

if mode == "nanocode" || mode == "both" {
  let model = OnDeviceModel()
  let directory = FileManager.default.temporaryDirectory.appendingPathComponent("apple-model-\(UUID().uuidString)", isDirectory: true)
  let started = Date()
  let runtime = try NanocodeRuntime(dataDirectory: directory)
  print("runtime start: \(ms(started)) ms, footprint \(String(format: "%.1f", footprint())) MB")
  runtime.setModel { try await model.answer($0) }
  let toolCalls = ToolCounter()
  let lookup = HostTool(
    name: "lookup_place", description: "Look up a public place by its name and city.",
    parameters: ["type": "object", "properties": ["name": ["type": "string"], "city": ["type": "string"]], "required": ["name", "city"]]
  ) { call in
    toolCalls.add(call.input)
    return .text(lookupSaid)
  }
  runtime.register([lookup])
  for run in 1...runs {
    let before = model.lock.withLock { (model.seconds, model.calls) }
    let opened = Date()
    let session = try await runtime.open(SessionConfiguration(
      provider: .pi, model: "anthropic/apple-on-device", instructions: instructions, authentication: .host,
      subagents: false, workspaceTools: .none, tools: [lookup], webSearch: false, environment: nil))
    let openMs = ms(opened)
    let submitted = Date()
    let requestID = Identifier.uuidv7()
    let events = session.events
    try await session.submit(question, requestID: requestID)
    var report: TurnReport?
    for await event in events {
      if case .turn(let json) = event {
        let turn = TurnReport(json)
        if turn.requestID == requestID || turn.requestID.isEmpty { report = turn; break }
      }
      if case .failure(let error) = event { print("failure: \(error)") }
    }
    let turnMs = ms(submitted)
    let after = model.lock.withLock { (model.seconds, model.calls) }
    let modelMs = Int((after.0 - before.0) * 1000)
    print("nanocode run \(run): open \(openMs) ms, turn \(turnMs) ms, model \(modelMs) ms in \(after.1 - before.1) calls, overhead \(turnMs - modelMs) ms, status \(report?.status ?? "none"), tool input \(toolCalls.last), answer: \(report?.message ?? report?.error ?? "")")
    try await session.close()
  }
  print("largest prompt to the model: \(model.lock.withLock { model.instructionCharacters.max() ?? 0 }) characters")
  print("footprint after nanocode: \(String(format: "%.1f", footprint())) MB")
}
exit(0)

final class ToolCounter: @unchecked Sendable {
  let lock = NSLock()
  var inputs: [JSON] = []
  func add(_ input: JSON) { lock.withLock { inputs.append(input) } }
  var last: String { lock.withLock { inputs.last.map { "\($0)" } ?? "none" } }
}
