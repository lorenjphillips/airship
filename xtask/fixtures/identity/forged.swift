import Darwin
import Foundation

func execString() -> String {
    var mib: [Int32] = [CTL_KERN, KERN_PROCARGS2, getpid()]
    var size = 0
    precondition(sysctl(&mib, 3, nil, &size, nil, 0) == 0)
    var bytes = [UInt8](repeating: 0, count: size)
    precondition(sysctl(&mib, 3, &bytes, &size, nil, 0) == 0)
    return String(decoding: bytes.dropFirst(MemoryLayout<Int32>.size).prefix(while: { $0 != 0 }), as: UTF8.self)
}

let original = execString()
let verifier = CommandLine.arguments[1]
let root = CommandLine.arguments[2]
precondition(original == root + "/bin/forged-process")
precondition(URL(fileURLWithPath: root).lastPathComponent.hasPrefix("as-safe-"))
let argv0 = CommandLine.unsafeArgv[0]!
let originalArgv = String(cString: argv0)
let expected = Array(original.utf8).map { CChar(bitPattern: $0) } + [0]
var found: UnsafeMutablePointer<CChar>?
for offset in 1...4096 {
    let candidate = argv0.advanced(by: -offset)
    if candidate.pointee == expected[0] && expected.indices.allSatisfy({ candidate[$0] == expected[$0] }) {
        found = candidate
        break
    }
}
guard let pointer = found else { fatalError("separate executable string unavailable") }
precondition(pointer != argv0)

func verify(_ mode: String) throws {
    let child = Process()
    child.executableURL = URL(fileURLWithPath: verifier)
    child.arguments = ["identity-probe", "--forged", mode, root + "/recorded.json", String(getpid())]
    child.standardInput = FileHandle.nullDevice
    try child.run()
    child.waitUntilExit()
    if child.terminationStatus != 0 { exit(child.terminationStatus) }
}

try verify("record")
precondition(unlink(original) == 0)
var vnode = [CChar](repeating: 0, count: 4096)
precondition(proc_pidpath(getpid(), &vnode, UInt32(vnode.count)) == 0)
for forged in ["/fixture/claude", "/fixture/codex"] {
    precondition(forged.utf8.count < original.utf8.count)
    for (index, byte) in forged.utf8.enumerated() { pointer[index] = CChar(bitPattern: byte) }
    pointer[forged.utf8.count] = 0
    precondition(execString() == forged)
    precondition(String(cString: argv0) == originalArgv)
    print("native executable string forged; vnode unavailable; argument vector unchanged")
    try verify("check")
}
