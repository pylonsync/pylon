import Foundation
import PylonClient

/// The user the server last named for a token. Lets the engine tell whose
/// session it starts with before a request answers.
struct TokenIdentity: Codable {
    var token: String
    var user: String?

    /// The user of `token`. `known == false` when the server has not named
    /// one for it on this device.
    static func user(of token: String?, in storage: PylonStorage, appName: String) -> (known: Bool, user: String?) {
        guard let token,
              let saved = storage.get(StorageKeys.identity(appName: appName)),
              let identity = try? JSONDecoder().decode(TokenIdentity.self, from: Data(saved.utf8)),
              identity.token == fingerprint(token)
        else { return (false, nil) }
        return (true, identity.user)
    }

    static func remember(_ user: String?, for token: String?, in storage: PylonStorage, appName: String) {
        let key = StorageKeys.identity(appName: appName)
        guard let token,
              let data = try? JSONEncoder().encode(TokenIdentity(token: fingerprint(token), user: user))
        else { return storage.remove(key) }
        let value = String(decoding: data, as: UTF8.self)
        if storage.get(key) != value { storage.set(key, value: value) }
    }

    /// A short, one-way mark of a token: tells whether two are the same
    /// without storing a second copy of it. (cyrb53, as in the TS client)
    static func fingerprint(_ token: String) -> String {
        var a: UInt32 = 0xdead_beef
        var b: UInt32 = 0x41c6_ce57
        for c in token.utf16 {
            a = (a ^ UInt32(c)) &* 2_654_435_761
            b = (b ^ UInt32(c)) &* 1_597_334_677
        }
        a = ((a ^ (a >> 16)) &* 2_246_822_507) ^ ((b ^ (b >> 13)) &* 3_266_489_909)
        b = ((b ^ (b >> 16)) &* 2_246_822_507) ^ ((a ^ (a >> 13)) &* 3_266_489_909)
        return String(UInt64(b & 0x1f_ffff) << 32 + UInt64(a), radix: 36)
    }
}
