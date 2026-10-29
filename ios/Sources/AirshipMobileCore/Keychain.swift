import Foundation
import Security

@MainActor
public protocol CredentialStore {
    func load() throws -> Connection?
    func save(_ connection: Connection) throws
    func remove() throws
}

// Injected in tests: no test needs to open a user's Keychain.
@MainActor
protocol KeychainAccess {
    func read(_ query: [String: Any]) -> (OSStatus, Data?)
    func update(_ query: [String: Any], attributes: [String: Any]) -> OSStatus
    func add(_ attributes: [String: Any]) -> OSStatus
    func delete(_ query: [String: Any]) -> OSStatus
}

@MainActor
private struct SystemKeychain: KeychainAccess {
    func read(_ query: [String: Any]) -> (OSStatus, Data?) {
        var item: CFTypeRef?
        let status = SecItemCopyMatching(query as CFDictionary, &item)
        return (status, item as? Data)
    }
    func update(_ query: [String: Any], attributes: [String: Any]) -> OSStatus {
        SecItemUpdate(query as CFDictionary, attributes as CFDictionary)
    }
    func add(_ attributes: [String: Any]) -> OSStatus { SecItemAdd(attributes as CFDictionary, nil) }
    func delete(_ query: [String: Any]) -> OSStatus { SecItemDelete(query as CFDictionary) }
}

@MainActor
public final class KeychainCredentialStore: CredentialStore {
    private let access: any KeychainAccess

    public init() { access = SystemKeychain() }
    init(access: any KeychainAccess) { self.access = access }

    private var query: [String: Any] {
        [kSecClass as String: kSecClassGenericPassword,
         kSecAttrService as String: "party.airship.mobile.connection",
         kSecAttrAccount as String: "primary",
         kSecAttrSynchronizable as String: false,
         kSecUseDataProtectionKeychain as String: true]
    }

    public func load() throws -> Connection? {
        var query = query
        query[kSecReturnData as String] = true
        query[kSecMatchLimit as String] = kSecMatchLimitOne
        let (status, data) = access.read(query)
        if status == errSecItemNotFound { return nil }
        guard status == errSecSuccess, let data,
              let connection = try? JSONDecoder().decode(Connection.self, from: data) else {
            throw MobileError(.credentials, "Saved connection unavailable", hint: "Unlock your device, or forget the saved connection.")
        }
        return connection
    }

    public func save(_ connection: Connection) throws {
        let attributes: [String: Any] = [
            kSecValueData as String: try JSONEncoder().encode(connection),
            kSecAttrAccessible as String: kSecAttrAccessibleWhenUnlockedThisDeviceOnly,
        ]
        var status = access.update(query, attributes: attributes)
        if status == errSecItemNotFound {
            status = access.add(query.merging(attributes) { _, new in new })
        }
        guard status == errSecSuccess else {
            throw MobileError(.credentials, "Couldn’t save the connection", hint: "Unlock your device and connect again.")
        }
    }

    public func remove() throws {
        let status = access.delete(query)
        guard status == errSecSuccess || status == errSecItemNotFound else {
            throw MobileError(.credentials, "Couldn’t forget the saved connection", hint: "The connection is closed. Unlock your device and try forgetting it again.")
        }
    }
}
