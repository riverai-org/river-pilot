package ai.river.pilot.kit

import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertTrue

/**
 * How the app reads version 1 pairing links, through river-pilot-mobile-ffi's reader (the one both apps
 * use): the links a River Pilot writes (`link` in crates/core/src/phones.rs), and hand-made ones. The
 * same links were compared with the kit's own reader before it went.
 */
class PairingLinkReaderTest {
    /** What a link reads as: its address, the River Pilot's id and name. Null: the link is refused. */
    private data class Read(val url: String, val host: String = "h1", val name: String = "Desk")

    private val pin = ByteArray(32) { 7 }.base64Url()
    private val code = ByteArray(32) { 9 }.base64Url()
    private val url = "wss%3A%2F%2F192.0.2.1%3A7842%2Fclient"
    private val base = "v=1&url=$url&pin=$pin&code=$code&host=h1&name=Desk"
    private val desk = Read("wss://192.0.2.1:7842/client")

    private fun link(fields: String) = "river-pilot://pair?$fields"

    private fun withUrl(address: String) = link(base.replace(url, address))

    private fun withName(name: String) = link(base.replace("name=Desk", name))

    private fun b64(byte: Int, count: Int) = ByteArray(count) { byte.toByte() }.base64Url()

    @Test
    fun theLinksARiverPilotWritesReadAsWritten() =
        check(
            "magicdns name" to
                (link(
                    base
                        .replace(url, "wss%3A%2F%2Fada-mac.tail1234.ts.net%3A8722%2Fclient")
                        .replace("name=Desk", "name=Ada%27s%20Mac%20%26%20co")
                ) to Read("wss://ada-mac.tail1234.ts.net:8722/client", name = "Ada's Mac & co")),
            "ipv6" to
                (withUrl("wss%3A%2F%2F%5Bfd7a%3A115c%3Aa1e0%3A%3A1%5D%3A8722%2Fclient") to
                    Read("wss://[fd7a:115c:a1e0::1]:8722/client")),
            "lan ipv4" to
                (withUrl("wss%3A%2F%2F192.168.1.20%3A8722%2Fclient") to
                    Read("wss://192.168.1.20:8722/client")),
            "emoji name" to
                (withName("name=%F0%9F%9A%A2%20Desk") to desk.copy(name = "\uD83D\uDEA2 Desk")),
            // The kit's own reader refused these two: java.net.URI finds no host in them.
            "host name with an underscore" to
                (withUrl("wss%3A%2F%2Fmy_box.local%3A8722%2Fclient") to
                    Read("wss://my_box.local:8722/client")),
            // The URL as the reader checked it: the host in punycode.
            "host name not in ASCII" to
                (withUrl("wss%3A%2F%2Fb%C3%BCcher.local%3A7842%2Fclient") to
                    Read("wss://xn--bcher-kva.local:7842/client")),
            "host name in punycode" to
                (withUrl("wss%3A%2F%2Fxn--bcher-kva.local%3A7842%2Fclient") to
                    Read("wss://xn--bcher-kva.local:7842/client")),
            "host name starting with a digit" to
                (withUrl("wss%3A%2F%2F3com.example%3A8722%2Fclient") to
                    Read("wss://3com.example:8722/client")),
            "single-label host" to
                (withUrl("wss%3A%2F%2Fdevbox%3A8722%2Fclient") to Read("wss://devbox:8722/client")),
            "host with a trailing dot" to
                (withUrl("wss%3A%2F%2Fmac.local.%3A7842%2Fclient") to
                    Read("wss://mac.local.:7842/client")),
            "host name" to
                (withUrl("wss%3A%2F%2Fmac.local%3A7842%2Fclient") to
                    Read("wss://mac.local:7842/client")),
        )

    @Test
    fun aLinkReadsTheSameHowEverItIsWritten() =
        check(
            "baseline" to (link(base) to desk),
            "url unescaped" to (withUrl("wss://192.0.2.1:7842/client") to desk),
            "prefix in capitals" to ("RIVER-PILOT://PAIR?$base" to desk),
            "whitespace around" to ("  \n${link(base)}\n " to desk),
            "no-break space before" to ("\u00A0${link(base)}" to desk),
            "next line after" to ("${link(base)}\u0085" to desk),
            "v escaped" to (link(base.replace("v=1", "v=%31")) to desk),
            "v twice, first wins" to (link("$base&v=2") to desk),
            "name twice, first wins" to (link("$base&name=Other") to desk),
            "an unknown field" to (link("$base&extra=1") to desk),
            "empty pairs" to (link(base.replace("&host", "&&host")) to desk),
            "code with an escaped letter" to
                (link(
                    base.replace(
                        "code=$code",
                        "code=${code.take(10)}%${"%02X".format(code[10].code)}${code.drop(11)}",
                    )
                ) to desk),
            "plus is a space" to (withName("name=Ada+Mac") to desk.copy(name = "Ada Mac")),
            "escaped plus" to (withName("name=Ada%2BMac") to desk.copy(name = "Ada+Mac")),
            "raw space" to (withName("name=Ada Mac") to desk.copy(name = "Ada Mac")),
            "hash in the name" to (withName("name=Desk#x") to desk.copy(name = "Desk#x")),
            "raw non-ASCII name" to (withName("name=Désk") to desk.copy(name = "Désk")),
            "equals sign in the name" to (withName("name=a=b") to desk.copy(name = "a=b")),
            "nul in the name" to (withName("name=a%00b") to desk.copy(name = "a\u0000b")),
            "no name" to (link(base.replace("&name=Desk", "")) to desk.copy(name = "")),
            "empty name" to (withName("name=") to desk.copy(name = "")),
            "name with no equals sign" to (withName("name") to desk.copy(name = "")),
            "field name escaped" to (withName("n%61me=Desk") to desk.copy(name = "")),
            "plus in the host" to
                (link(base.replace("host=h1", "host=h+1")) to desk.copy(host = "h 1")),
            "url without a port" to
                (withUrl("wss%3A%2F%2F192.0.2.1%2Fclient") to Read("wss://192.0.2.1/client")),
            "url with a query" to
                (withUrl("wss%3A%2F%2F192.0.2.1%3A7842%2Fclient%3Fx%3D1") to
                    Read("wss://192.0.2.1:7842/client?x=1")),
            "url with a fragment" to
                (withUrl("wss%3A%2F%2F192.0.2.1%3A7842%2Fclient%23x") to
                    Read("wss://192.0.2.1:7842/client#x")),
            "url with a user" to
                (withUrl("wss%3A%2F%2Fu%40192.0.2.1%3A7842%2Fclient") to
                    Read("wss://u@192.0.2.1:7842/client")),
            "url to ipv6 loopback" to
                (withUrl("wss%3A%2F%2F%5B%3A%3A1%5D%3A7842%2Fclient") to
                    Read("wss://[::1]:7842/client")),
            // The URL as the reader checked it, which is the one the phone dials.
            "url with a dot segment" to
                (withUrl("wss%3A%2F%2F192.0.2.1%3A7842%2F.%2Fclient") to
                    Read("wss://192.0.2.1:7842/client")),
            "url with a trailing space" to
                (withUrl("wss%3A%2F%2F192.0.2.1%3A7842%2Fclient%20") to
                    Read("wss://192.0.2.1:7842/client")),
            "url with a tab in its path" to
                (withUrl("wss%3A%2F%2F192.0.2.1%3A7842%2Fcli%09ent") to
                    Read("wss://192.0.2.1:7842/client")),
            "pin with its unused bits set" to
                (link(base.replace("pin=$pin", "pin=${pin.dropLast(1)}B")) to desk),
        )

    @Test
    fun aMalformedLinkIsRefused() {
        val standard =
            java.util.Base64.getEncoder()
                .withoutPadding()
                .encodeToString(ByteArray(32) { 0xFB.toByte() })
        check(
            "name not UTF-8" to (withName("name=%FF") to null),
            "name overlong" to (withName("name=%C0%AF") to null),
            "bad escape" to (withName("name=%zz") to null),
            "signed escape" to (withName("name=%+1") to null),
            "empty version" to (link(base.replace("v=1", "v=")) to null),
            "no host" to (link(base.replace("&host=h1", "")) to null),
            "control character before" to ("\u001C${link(base)}" to null),
            "url with a trailing slash" to
                (withUrl("wss%3A%2F%2F192.0.2.1%3A7842%2Fclient%2F") to null),
            "url with an escaped path" to
                (withUrl("wss%3A%2F%2F192.0.2.1%3A7842%2F%2563lient") to null),
            "url scheme in capitals" to (withUrl("WSS%3A%2F%2F192.0.2.1%3A7842%2Fclient") to null),
            "url without a host" to (withUrl("wss%3A%2F%2F%2Fclient") to null),
            "url port out of range" to (withUrl("wss%3A%2F%2F192.0.2.1%3A99999%2Fclient") to null),
            "url with a space in its path" to
                (withUrl("wss%3A%2F%2F192.0.2.1%3A7842%2Fcli%20ent") to null),
            "url with backslashes" to (withUrl("wss%3A%5C%5C192.0.2.1%3A7842%2Fclient") to null),
            "pin padded" to (link(base.replace("pin=$pin", "pin=$pin%3D")) to null),
            "pin in the standard alphabet" to
                (link(
                    base.replace("pin=$pin", "pin=" + java.net.URLEncoder.encode(standard, "UTF-8"))
                ) to null),
            "pin of 31 bytes" to (link(base.replace("pin=$pin", "pin=${b64(7, 31)}")) to null),
            "code of 31 bytes" to (link(base.replace("code=$code", "code=${b64(9, 31)}")) to null),
            "code of 33 bytes" to (link(base.replace("code=$code", "code=${b64(9, 33)}")) to null),
        )
    }

    private fun check(vararg cases: Pair<String, Pair<String, Read?>>) {
        val wrong =
            cases.mapNotNull { (name, case) ->
                val (text, expected) = case
                val read =
                    try {
                        val link = PairingLink.parse(text)
                        val address = link.address as RiverPilotAddress.Pinned
                        assertEquals(32, address.pin.size, name)
                        assertEquals(code, link.code, name)
                        Read(address.url, link.host, link.name)
                    } catch (refused: PairingLinkProblem) {
                        val message = refused.message.orEmpty()
                        assertTrue(message.isNotEmpty(), name)
                        // A refusal says why, and never repeats the code, as written or read.
                        val written =
                            Regex("code=([^&]*)").find(text)?.groupValues?.get(1).orEmpty()
                        for (secret in
                            listOf(code, written, java.net.URLDecoder.decode(written, "UTF-8"))) {
                            assertTrue(secret.length < 8 || secret !in message, "$name: $message")
                        }
                        null
                    }
                if (read == expected) null else "$name: expected $expected, read $read"
            }
        assertEquals(emptyList(), wrong)
    }
}
