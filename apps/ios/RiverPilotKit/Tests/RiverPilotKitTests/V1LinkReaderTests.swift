import Foundation
import Testing

@testable import RiverPilotKit

/// The library's reader of version 1 links, as the app sees it. The table
/// holds every link the app's older reader was compared on before it gave
/// way to the library's, with what the library makes of each; the links a
/// River Pilot writes must read back exactly, whatever its name holds.
@Suite struct V1LinkReaderTests {
    private static let pin = Data(repeating: 7, count: Direct.pinBytes)
    private static let code = Data(repeating: 9, count: Direct.codeBytes).base64URL
    private static let url = "wss%3A%2F%2F192.0.2.1%3A7842%2Fclient"
    private static let base = "v=1&url=\(url)&pin=\(pin.base64URL)&code=\(code)&host=h1&name=Desk"

    /// What a link reads as: its address, host and name, or nothing when
    /// it is refused. The pin and code are checked to be the link's own.
    struct Read: Equatable, CustomTestStringConvertible {
        var url: String
        var host = "h1"
        var name = "Desk"

        var testDescription: String { "\(url) host \(host) name \(name)" }
    }

    private static let address = "wss://192.0.2.1:7842/client"

    private static func link(_ fields: String) -> String { "river-pilot://pair?\(fields)" }

    private static func with(_ old: String, _ new: String, in fields: String = base) -> String {
        link(fields.replacingOccurrences(of: old, with: new))
    }

    static let cases: [(String, String, Read?)] = {
        let pinNonzero = String(pin.base64URL.dropLast()) + "B"
        let standard = Data(repeating: 0xFB, count: 32).base64EncodedString().replacingOccurrences(of: "=", with: "")
            .addingPercentEncoding(withAllowedCharacters: .alphanumerics)!
        let escaped = code.prefix(10) + "%" + String(format: "%02X", Character(String(code.dropFirst(10).prefix(1))).asciiValue!)
            + code.dropFirst(11)
        return [
            ("as a River Pilot writes it", link(base), Read(url: address)),
            ("a plus in the name is a space", with("name=Desk", "name=Ada+Mac"), Read(url: address, name: "Ada Mac")),
            ("an escaped plus is a plus", with("name=Desk", "name=Ada%2BMac"), Read(url: address, name: "Ada+Mac")),
            ("a raw space", with("name=Desk", "name=Ada Mac"), Read(url: address, name: "Ada Mac")),
            ("a raw hash", with("name=Desk", "name=Desk#x"), Read(url: address, name: "Desk#x")),
            ("raw non-ASCII", with("name=Desk", "name=Désk"), Read(url: address, name: "Désk")),
            ("an escape that is not UTF-8", with("name=Desk", "name=%FF"), nil),
            ("a malformed escape", with("name=Desk", "name=%zz"), nil),
            ("an equals sign in a value", with("name=Desk", "name=a=b"), Read(url: address, name: "a=b")),
            ("no name", with("&name=Desk", ""), Read(url: address, name: "")),
            ("an empty name", with("name=Desk", "name="), Read(url: address, name: "")),
            ("a name with no equals sign", with("name=Desk", "name"), Read(url: address, name: "")),
            ("a field given twice: the first", link(base + "&name=Other"), Read(url: address)),
            ("an escaped field name is not decoded", with("name=Desk", "n%61me=Desk"), Read(url: address, name: "")),
            ("the version given twice: the first", link(base + "&v=2"), Read(url: address)),
            ("an escaped version", with("v=1", "v=%31"), Read(url: address)),
            ("an empty version", with("v=1", "v="), nil),
            ("no host", with("&host=h1", ""), nil),
            ("a plus in the host is a space", with("host=h1", "host=h+1"), Read(url: address, host: "h 1")),
            ("a field it does not know", link(base + "&extra=1"), Read(url: address)),
            ("empty pairs", with("&host", "&&host"), Read(url: address)),
            ("the prefix in capitals", "RIVER-PILOT://PAIR?" + base, Read(url: address)),
            ("whitespace around it", "  \n" + link(base) + "\n ", Read(url: address)),
            ("an address not escaped", with(url, "wss://192.0.2.1:7842/client"), Read(url: address)),
            ("a trailing slash", with(url, "wss%3A%2F%2F192.0.2.1%3A7842%2Fclient%2F"), nil),
            ("an escaped path", with(url, "wss%3A%2F%2F192.0.2.1%3A7842%2F%2563lient"), nil),
            ("the scheme in capitals", with(url, "WSS%3A%2F%2F192.0.2.1%3A7842%2Fclient"), nil),
            ("no host in the address", with(url, "wss%3A%2F%2F%2Fclient"), nil),
            ("a port out of range", with(url, "wss%3A%2F%2F192.0.2.1%3A99999%2Fclient"), nil),
            ("no port", with(url, "wss%3A%2F%2F192.0.2.1%2Fclient"), Read(url: "wss://192.0.2.1/client")),
            ("a query in the address", with(url, "wss%3A%2F%2F192.0.2.1%3A7842%2Fclient%3Fx%3D1"), Read(url: address + "?x=1")),
            ("a fragment in the address", with(url, "wss%3A%2F%2F192.0.2.1%3A7842%2Fclient%23x"), Read(url: address + "#x")),
            ("a user in the address", with(url, "wss%3A%2F%2Fu%40192.0.2.1%3A7842%2Fclient"), Read(url: "wss://u@192.0.2.1:7842/client")),
            ("an IPv6 address", with(url, "wss%3A%2F%2F%5B%3A%3A1%5D%3A7842%2Fclient"), Read(url: "wss://[::1]:7842/client")),
            ("a host name", with(url, "wss%3A%2F%2Fmac.local%3A7842%2Fclient"), Read(url: "wss://mac.local:7842/client")),
            ("a non-ASCII host name", with(url, "wss%3A%2F%2Fb%C3%BCcher.local%3A7842%2Fclient"),
             Read(url: "wss://xn--bcher-kva.local:7842/client")),
            ("a space in the path", with(url, "wss%3A%2F%2F192.0.2.1%3A7842%2Fcli%20ent"), nil),
            ("backslashes", with(url, "wss%3A%5C%5C192.0.2.1%3A7842%2Fclient"), nil),
            ("a padded pin", with("pin=\(pin.base64URL)", "pin=\(pin.base64URL)%3D"), nil),
            ("a pin whose last letter has spare bits set", with("pin=\(pin.base64URL)", "pin=\(pinNonzero)"), Read(url: address)),
            ("a pin in the standard alphabet", with("pin=\(pin.base64URL)", "pin=\(standard)"), nil),
            ("a 31-byte pin", with("pin=\(pin.base64URL)", "pin=\(Data(repeating: 7, count: 31).base64URL)"), nil),
            ("a 31-byte code", with("code=\(code)", "code=\(Data(repeating: 9, count: 31).base64URL)"), nil),
            ("a 33-byte code", with("code=\(code)", "code=\(Data(repeating: 9, count: 33).base64URL)"), nil),
            ("a code with an escaped letter", with("code=\(code)", "code=\(escaped)"), Read(url: address)),
        ]
    }()

    @Test(arguments: cases.indices)
    func eachLinkReadsAsTheLibraryReadsIt(index: Int) {
        let (what, text, expected) = Self.cases[index]
        let read: Read?
        do {
            let link = try PairingLink(parsing: text)
            #expect(link.code == Self.code, "\(what): the link's own code")
            #expect(link.pin.count == Direct.pinBytes, "\(what): the link's own pin")
            read = Read(url: link.url.absoluteString, host: link.host, name: link.name)
        } catch {
            #expect(error is PairingLinkProblem, "\(what): refused as a pairing link problem")
            read = nil
        }
        #expect(read == expected, "\(what)")
    }

    /// `percent-encoding`'s `urlencoding::encode`, as a River Pilot writes its
    /// links (`phones::link`): every byte but the unreserved ones escaped.
    private static func encode(_ text: String) -> String {
        text.addingPercentEncoding(
            withAllowedCharacters: CharacterSet(charactersIn: "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-._~"))!
    }

    @Test(arguments: [
        ("192.168.1.20", "7b2c9e40-5a3d-4c8e-b1f2-0d9e8c7b6a5f", "Ada's MacBook Pro"),
        ("ada-mac.tail1234.ts.net", "7b2c9e40", "C++ box #1"),
        ("[fd7a:115c:a1e0::1]", "h+1/with?odd&=", "Désk & Co = 100%"),
        ("mac.local", "h1", "  spaced  "),
        ("10.0.0.2", "h1", ""),
        ("10.0.0.2", "h1", "🛥️ Boat"),
    ])
    func aLinkARiverPilotWritesReadsBackExactly(address: String, host: String, name: String) throws {
        let url = "wss://\(address):8722/client"
        let text = "river-pilot://pair?v=1&url=\(Self.encode(url))&pin=\(Self.pin.base64URL)&code=\(Self.code)&host=\(Self.encode(host))&name=\(Self.encode(name))"
        let link = try PairingLink(parsing: text)
        #expect(link.url == URL(string: url))
        #expect(link.pin == Self.pin)
        #expect(link.code == Self.code)
        #expect(link.host == host)
        #expect(link.name == name)
    }
}
