import Foundation
import Security
@testable import AirshipMobileCore

@MainActor
final class FakeKeychain: KeychainAccess {
    var data: Data?
    var failure: OSStatus?
    var reads: [[String: Any]] = []
    var updates: [[String: Any]] = []
    var additions: [[String: Any]] = []
    var deletions: [[String: Any]] = []
    func read(_ query: [String: Any]) -> (OSStatus, Data?) {
        reads.append(query)
        return (failure ?? (data == nil ? errSecItemNotFound : errSecSuccess), data)
    }
    func update(_ query: [String: Any], attributes: [String: Any]) -> OSStatus {
        updates.append(attributes)
        if let failure { return failure }
        guard data != nil else { return errSecItemNotFound }
        data = attributes[kSecValueData as String] as? Data
        return errSecSuccess
    }
    func add(_ attributes: [String: Any]) -> OSStatus {
        additions.append(attributes)
        if let failure { return failure }
        data = attributes[kSecValueData as String] as? Data
        return errSecSuccess
    }
    func delete(_ query: [String: Any]) -> OSStatus {
        deletions.append(query)
        if let failure { return failure }
        data = nil
        return errSecSuccess
    }
}

@MainActor
final class KeychainTests {
    func testDeviceOnlyStorageRoundTripAndExplicitRemoval() throws {
        let fake = FakeKeychain()
        let store = KeychainCredentialStore(access: fake)
        try expectNil(try store.load())
        let connection = try Connection(serverURL: "https://controller.example", token: "fixture-secret")
        try store.save(connection)
        let attributes = try require(fake.additions.first)
        try expectEqual(attributes[kSecAttrAccessible as String] as? String, kSecAttrAccessibleWhenUnlockedThisDeviceOnly as String)
        try expectEqual(attributes[kSecAttrSynchronizable as String] as? Bool, false)
        try expectEqual(attributes[kSecUseDataProtectionKeychain as String] as? Bool, true)
        try expectEqual(attributes[kSecAttrService as String] as? String, "party.airship.mobile.connection")
        try expectEqual(try store.load(), connection)
        try expectEqual(fake.deletions.count, 0)
        try store.remove()
        try expectEqual(fake.deletions.count, 1)
        try expectNil(try store.load())
    }

    func testLockedKeychainNeverFallsBackOrDeletesOldCredentials() throws {
        let fake = FakeKeychain()
        let store = KeychainCredentialStore(access: fake)
        let original = try Connection(serverURL: "https://controller.example", token: "original-secret")
        try store.save(original)
        let originalData = fake.data
        fake.failure = errSecInteractionNotAllowed
        try expectThrows(try store.load())
        try expectThrows(try store.save(Connection(serverURL: "https://other.example", token: "replacement-secret")))
        try expectEqual(fake.data, originalData)
        try expectEqual(fake.deletions.count, 0)
        try expectEqual(fake.additions.count, 1)
        try expectThrows(try store.remove())
        fake.failure = nil
        try expectEqual(try store.load(), original)
        fake.data = Data(#"{"origin":"http://controller.example","token":"bad"}"#.utf8)
        try expectThrows(try store.load())
    }
}
