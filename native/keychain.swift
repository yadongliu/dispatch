import Foundation
import Security

// A private IPC helper: all requests arrive on stdin, never argv. Never print errors.
// Any same-user process can run it, so it serves only Dispatch's own items and never replaces one.
let dispatchService = "dispatch.v2"
// Each item lists the servers it may be sent to: the marker, then protocol:host:port entries.
let bindingMarker = "dispatch.binding.v1"
#if DISPATCH_TEST_KEYCHAIN
let requestKeys: Set = ["operation", "service", "account", "value", "destinations", "keychainPath"]
#else
let requestKeys: Set = ["operation", "service", "account", "value", "destinations"]
#endif
func fail() -> Never { exit(3) }
guard SecKeychainSetUserInteractionAllowed(false) == errSecSuccess else { fail() }
var input = Data()
while true {
    do {
        guard let chunk = try FileHandle.standardInput.read(upToCount: 4096), !chunk.isEmpty else { break }
        input.append(chunk)
    } catch { fail() }
    if input.count > 131072 { fail() }
}
guard let request = try? JSONSerialization.jsonObject(with: input) as? [String: String],
      let operation = request["operation"], ["get", "release", "create", "bind"].contains(operation),
      let service = request["service"], let account = request["account"],
      service == dispatchService,
      !account.isEmpty, account.utf8.count <= 1024, !account.contains("\0"),
      Set(request.keys).isSubset(of: requestKeys)
else { fail() }
let destinations = (request["destinations"] ?? "").split(separator: " ", omittingEmptySubsequences: false).map(String.init).filter { !$0.isEmpty }
// "release" ignores the binding. Dispatch uses it only while a person approves a new server.
guard operation == "release" ? request["destinations"] == nil : !destinations.isEmpty,
      operation != "get" || destinations.count == 1,
      destinations.count <= 16, destinations.allSatisfy({ $0.utf8.count <= 300 && $0.utf8.allSatisfy { $0 > 32 && $0 < 127 } })
else { fail() }
func encoded(_ entries: [String]) -> Data { Data(([bindingMarker] + entries).joined(separator: " ").utf8) }
/// The bound servers; none for an item without a binding. Unrecognized data is never replaced.
func bound(_ item: [String: Any]) -> [String] {
    guard let data = item[kSecAttrGeneric as String] as? Data, !data.isEmpty else { return [] }
    guard data.count <= 8192, let text = String(data: data, encoding: .utf8) else { fail() }
    let parts = text.split(separator: " ").map(String.init)
    guard parts.first == bindingMarker else { fail() }
    return Array(parts.dropFirst())
}
var query: [String: Any] = [kSecClass as String: kSecClassGenericPassword,
    kSecAttrService as String: service, kSecAttrAccount as String: account,
    kSecUseAuthenticationUI as String: kSecUseAuthenticationUIFail]
#if DISPATCH_TEST_KEYCHAIN
// Test builds only: a release helper must not open a Keychain file the caller names.
var keychain: SecKeychain?
if let path = request["keychainPath"] {
    guard SecKeychainOpen(path, &keychain) == errSecSuccess, let keychain else { fail() }
    if operation != "create" { query[kSecMatchSearchList as String] = [keychain] }
    else { query[kSecUseKeychain as String] = keychain }
}
#endif
if operation == "create" {
    guard let value = request["value"], !value.isEmpty, value.utf8.count <= 16384 else { fail() }
    query[kSecValueData as String] = Data(value.utf8)
    query[kSecAttrGeneric as String] = encoded(destinations)
    guard SecItemAdd(query as CFDictionary, nil) == errSecSuccess else { fail() }
} else {
    guard request["value"] == nil else { fail() }
    var lookup = query
    lookup[kSecReturnAttributes as String] = true
    lookup[kSecReturnData as String] = operation != "bind"
    lookup[kSecMatchLimit as String] = kSecMatchLimitOne
    var result: CFTypeRef?
    guard SecItemCopyMatching(lookup as CFDictionary, &result) == errSecSuccess, let item = result as? [String: Any] else { fail() }
    let current = bound(item)
    if operation == "bind" {
        let added = destinations.filter { !current.contains($0) }
        if !added.isEmpty {
            guard current.count + added.count <= 16,
                  SecItemUpdate(query as CFDictionary, [kSecAttrGeneric as String: encoded(current + added)] as CFDictionary) == errSecSuccess
            else { fail() }
        }
    } else {
        // Value and binding come from one lookup, so they always describe the same item.
        guard operation == "release" || current.contains(destinations[0]),
              let data = item[kSecValueData as String] as? Data, !data.isEmpty, data.count <= 16384 else { fail() }
        FileHandle.standardOutput.write(data)
    }
}
