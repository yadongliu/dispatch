import Foundation
import Security

// Opt-in integration test. Only touches a newly created, temporary keychain.
// Arguments: a helper built with DISPATCH_TEST_KEYCHAIN, then a release helper.
let testHelper = CommandLine.arguments[1], releaseHelper = CommandLine.arguments[2]
enum TestFailure: Error { case assertion(String) }
func check(_ condition: Bool, _ label: String) throws {
    if !condition { throw TestFailure.assertion(label) }
}
func runTest() throws {
let directory = FileManager.default.temporaryDirectory.appendingPathComponent("dispatch-keychain-\(UUID().uuidString)")
try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
let path = directory.appendingPathComponent("test.keychain").path
let password = UUID().uuidString
var keychain: SecKeychain?
defer {
    if let keychain { SecKeychainDelete(keychain) }
    try? FileManager.default.removeItem(at: directory)
}
try check(SecKeychainSetUserInteractionAllowed(false) == errSecSuccess, "disable interaction")
let created = password.withCString { bytes in
    SecKeychainCreate(path, UInt32(password.utf8.count), bytes, false, nil, &keychain)
}
try check(created == errSecSuccess && keychain != nil, "create isolated keychain")
func call(_ operation: String, _ value: String? = nil, service: String = "dispatch.v2", account: String = "test",
    to destinations: String? = "imap:mail.example.com:993", helper: String = testHelper) throws -> (Int32, Data) {
    let process = Process()
    process.executableURL = URL(fileURLWithPath: helper)
    process.environment = [:]
    let input = Pipe(), output = Pipe()
    process.standardInput = input
    process.standardOutput = output
    process.standardError = FileHandle.nullDevice
    var request = ["operation": operation, "service": service, "account": account, "keychainPath": path]
    if let value { request["value"] = value }
    if let destinations { request["destinations"] = destinations }
    try process.run()
    input.fileHandleForWriting.write(try JSONSerialization.data(withJSONObject: request))
    try input.fileHandleForWriting.close()
    let data = output.fileHandleForReading.readDataToEndOfFile()
    process.waitUntilExit()
    return (process.terminationStatus, data)
}
let missing = try call("get")
try check(missing.0 == 3 && missing.1.isEmpty, "missing secret")
let secret = "  temporary 日本\n\n"
let stored = try call("create", secret)
try check(stored.0 == 0 && stored.1.isEmpty, "store")
let duplicate = try call("create", "must not replace")
try check(duplicate.0 == 3 && duplicate.1.isEmpty, "create refuses overwrite")
let read = try call("get")
try check(read.0 == 0 && read.1 == Data(secret.utf8), "read exact secret bytes")
let replaced = try call("set", "replacement")
try check(replaced.0 == 3 && replaced.1.isEmpty, "set is not an operation")
let unchanged = try call("get")
try check(unchanged.1 == Data(secret.utf8), "secret unchanged after set")

let imap = "imap:mail.example.com:993", smtp = "smtp:mail.example.com:587"
func refused(_ result: (Int32, Data), _ label: String) throws { try check(result.0 == 3 && result.1.isEmpty, label) }
for other in ["imap:attacker.example:993", "imap:mail.example.com:994", smtp, "imap:mail.example.com", "dispatch.binding.v1", "\(imap) imap:attacker.example:993", "", " "] {
    try refused(call("get", to: other), "refuse to send to '\(other)'")
}
try refused(call("get", to: nil), "get needs a destination")
try refused(call("create", "value", account: "unbound", to: nil), "create needs a destination")
try refused(call("release"), "release takes no destination")
try refused(call("bind", "value", to: smtp), "bind takes no value")
try check(call("release", to: nil).1 == Data(secret.utf8), "release for an attended check")
for _ in 1...2 { try check(call("bind", to: smtp).0 == 0, "bind another server") }
try check(call("get", to: smtp).1 == Data(secret.utf8) && call("get").1 == Data(secret.utf8), "read for both bound servers")
try refused(call("get", to: "smtp:attacker.example:587"), "other servers stay refused after bind")
try refused(call("bind", account: "absent", to: smtp), "bind does not create an item")

// Items the helper is trusted to read, so only its service rule separates the two results.
func addTrusted(_ service: String, account: String = "trusted", generic: String? = nil) throws {
    var application: SecTrustedApplication?
    var access: SecAccess?
    try check(SecTrustedApplicationCreateFromPath(testHelper, &application) == errSecSuccess, "trust helper")
    try check(SecAccessCreate("dispatch test" as CFString, [application!] as CFArray, &access) == errSecSuccess, "create access")
    var item: [String: Any] = [kSecClass as String: kSecClassGenericPassword, kSecUseKeychain as String: keychain!,
        kSecAttrService as String: service, kSecAttrAccount as String: account, kSecAttrAccess as String: access!,
        kSecValueData as String: Data("trusted value".utf8)]
    if let generic { item[kSecAttrGeneric as String] = Data(generic.utf8) }
    try check(SecItemAdd(item as CFDictionary, nil) == errSecSuccess, "add trusted item")
}
try addTrusted("dispatch.v2")
try addTrusted("another.app")
try refused(call("get", account: "trusted"), "an unbound item is not sent anywhere")
try check(call("bind", account: "trusted").0 == 0, "bind an item created elsewhere")
try addTrusted("dispatch.v2", account: "preset", generic: "dispatch.binding.v1 \(imap)")
try check(call("get", account: "preset").0 == 0, "honor a binding set when the item was created")
try addTrusted("dispatch.v2", account: "foreign", generic: "other data")
try refused(call("bind", account: "foreign"), "keep unrecognized item data")
let own = try call("get", account: "trusted")
try check(own.0 == 0 && own.1 == Data("trusted value".utf8), "read a trusted Dispatch item")
for service in ["another.app", "dispatch.v2.other", "DISPATCH.V2", ""] {
    let other = try call("get", service: service, account: "trusted")
    try check(other.0 == 3 && other.1.isEmpty, "refuse to read service '\(service)'")
    let added = try call("create", "value", service: service, account: "new")
    try check(added.0 == 3 && added.1.isEmpty, "refuse to create in service '\(service)'")
}
// The same request succeeds against the test build above, so this isolates keychainPath.
let release = try call("get", helper: releaseHelper)
try check(release.0 == 3 && release.1.isEmpty, "release build refuses keychainPath")
try check(SecKeychainLock(keychain) == errSecSuccess, "lock")
let locked = try call("get")
try check(locked.0 == 3 && locked.1.isEmpty, "locked keychain fails without UI")
print("Keychain integration passed: missing, create, no overwrite, read, no replace, server binding, other services refused, release refuses keychainPath, locked/no-UI")

}
do { try runTest() }
catch { fputs("Keychain integration failed: \(error)\n", stderr); exit(1) }
