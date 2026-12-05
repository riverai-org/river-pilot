package ai.river.pilot.kit

import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.channels.Channel
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import okio.ByteString
import java.io.IOException
import java.net.ConnectException
import java.net.NoRouteToHostException
import java.net.SocketTimeoutException
import java.net.UnknownHostException
import java.security.MessageDigest
import java.security.cert.X509Certificate
import java.security.cert.CertificateException
import java.util.concurrent.Semaphore
import java.util.concurrent.TimeUnit
import javax.net.ssl.HostnameVerifier
import javax.net.ssl.SSLContext
import javax.net.ssl.SSLException
import javax.net.ssl.SSLPeerUnverifiedException
import javax.net.ssl.X509TrustManager

/**
 * Trusts exactly the certificate key that hashes to `pin`: a River Pilot daemon's
 * own self-signed certificate, whatever names and dates it carries. Nothing
 * else is trusted, and there is no fallback.
 */
class PinnedCertificateTrust(
    private val pin: ByteArray,
) : X509TrustManager {
    fun trusts(certificate: X509Certificate?): Boolean =
        certificate != null && MessageDigest.isEqual(Direct.pin(certificate), pin)

    override fun checkServerTrusted(
        chain: Array<out X509Certificate>?,
        authType: String?,
    ) {
        val leaf = chain?.firstOrNull() ?: throw CertificateException("no certificate")
        if (!trusts(leaf)) throw CertificateException("this isn’t the River Pilot this phone paired with: its certificate changed")
    }

    override fun checkClientTrusted(
        chain: Array<out X509Certificate>?,
        authType: String?,
    ): Unit = throw CertificateException("a phone accepts no client certificates")

    override fun getAcceptedIssuers(): Array<X509Certificate> = emptyArray()

    /** The name check, done by the key: the pinned key is the River Pilot whatever name it answers to. */
    val hostnames =
        HostnameVerifier { _, session ->
            trusts(runCatching { session.peerCertificates.firstOrNull() as? X509Certificate }.getOrNull())
        }
}

/**
 * Opens OkHttp WebSockets. With `certificatePin`, only a River Pilot daemon whose
 * certificate key hashes to it is trusted (`PinnedCertificateTrust`); there is
 * no fallback to the platform's trust. Without one only `ws://` is reachable,
 * which tests use: `RelayClient` refuses any URL but `wss://`. The upgrade
 * never follows an HTTP redirect, so it reaches only the paired computer's
 * address.
 *
 * OkHttp has no call that sends one ping and waits for its pong, so it pings
 * every `pingMillis` itself and fails the socket when a pong is missing at the
 * next ping. `WebSocketConnection.ping` then only reports whether the socket
 * has failed. The default lets a pong take the 10 seconds the iOS client allows.
 */
class OkHttpWebSocketOpener(
    private val certificatePin: ByteArray? = null,
    private val pingMillis: Long = 10_000,
) : WebSocketOpener {
    override suspend fun open(request: RelayRequest): WebSocketConnection {
        // Each connection has its own client, released when the connection is closed.
        val builder =
            OkHttpClient
                .Builder()
                .followRedirects(false)
                .connectTimeout(request.timeoutMillis, TimeUnit.MILLISECONDS)
                .readTimeout(0, TimeUnit.MILLISECONDS)
                .pingInterval(pingMillis, TimeUnit.MILLISECONDS)
        if (certificatePin != null) {
            val trust = PinnedCertificateTrust(certificatePin)
            val context = SSLContext.getInstance("TLS").apply { init(null, arrayOf(trust), null) }
            builder.sslSocketFactory(context.socketFactory, trust).hostnameVerifier(trust.hostnames)
        }
        val client = builder.build()
        val connection = OkHttpWebSocketConnection(client)
        val call =
            Request
                .Builder()
                .url(request.url)
                .build()
        val socket = client.newWebSocket(call, connection)
        connection.socket = socket
        try {
            connection.opened.await()
        } catch (error: Throwable) {
            connection.close()
            throw error
        }
        return connection
    }
}

private class OkHttpWebSocketConnection(
    private val client: OkHttpClient,
) : WebSocketListener(),
    WebSocketConnection {
    lateinit var socket: WebSocket
    val opened = CompletableDeferred<Unit>()
    // Frames received but not yet read, bounded by count and, for small frames, by their total
    // size, with one extra slot for a large snapshot or image. A frame of any size is accepted:
    // there is no cap on one message. Sizes are UTF-16 units for text or bytes for binary. Decode
    // binary frames on the consumer, keeping the OkHttp reader free for pongs.
    private val smallFrameSpace = Semaphore(SMALL_FRAME_BUDGET)
    private val largeFrameSlot = Semaphore(1)
    private class Frame(val text: () -> String, val space: Semaphore, val permits: Int) {
        fun release() = space.release(permits)
    }
    private val frames = Channel<Frame>(capacity = RECEIVED_FRAMES, onUndeliveredElement = Frame::release)

    @Volatile private var failure: Exception? = null

    override fun onOpen(
        webSocket: WebSocket,
        response: Response,
    ) {
        opened.complete(Unit)
    }

    override fun onMessage(
        webSocket: WebSocket,
        text: String,
    ) {
        enqueue(webSocket, text.length) { text }
    }

    override fun onMessage(
        webSocket: WebSocket,
        bytes: ByteString,
    ) {
        enqueue(webSocket, bytes.size, bytes::utf8)
    }

    private fun enqueue(webSocket: WebSocket, size: Int, text: () -> String) {
        if (failure != null) return
        val large = size > SMALL_FRAME_BUDGET
        val space = if (large) largeFrameSlot else smallFrameSpace
        val permits = if (large) 1 else size
        if (space.tryAcquire(permits)) {
            val frame = Frame(text, space, permits)
            val accepted = frames.trySend(frame)
            if (accepted.isSuccess) return
            frame.release()
            if (accepted.isClosed) return
        }
        // Too far behind: keep the accepted prefix (including tombstones), then fail receive so
        // the client reconnects and reloads a fresh snapshot; nothing is dropped. send and ping
        // see the failure immediately if the store is still busy.
        if (fail(IOException("River Pilot receive buffer exceeded"))) webSocket.cancel()
    }

    override fun onClosing(
        webSocket: WebSocket,
        code: Int,
        reason: String,
    ) {
        // Record the computer's close before answering it: answering lets OkHttp's writer report
        // onClosed, which must not win and hide a refusal behind a plain close.
        fail(RelayError.SocketClosed(code, reason))
        webSocket.close(code, null)
    }

    override fun onClosed(
        webSocket: WebSocket,
        code: Int,
        reason: String,
    ) {
        fail(RelayError.Closed())
    }

    override fun onFailure(
        webSocket: WebSocket,
        t: Throwable,
        response: Response?,
    ) {
        fail(describe(t))
    }

    @Synchronized
    private fun fail(error: Exception): Boolean {
        if (failure != null) return false
        failure = error
        opened.completeExceptionally(error)
        frames.close(error)
        return true
    }

    override suspend fun send(text: String) {
        failure?.let { throw it }
        if (!socket.send(text)) throw failure ?: RelayError.Closed()
    }

    override suspend fun receive(): String {
        val frame = frames.receive()
        frame.release()
        return frame.text()
    }

    override suspend fun ping() {
        failure?.let { throw it }
    }

    override fun seal() {
        fail(RelayError.Closed())
        socket.cancel()
    }

    override fun close() {
        seal()
        frames.cancel()
        client.dispatcher.executorService.shutdown()
        client.connectionPool.evictAll()
    }

    private companion object {
        // The receive buffer: 256 frames, 4 MiB of small frames, and one large frame. When a frame
        // does not fit, the connection is replaced and the store reloads a fresh snapshot, so
        // nothing is lost.
        const val RECEIVED_FRAMES = 256
        const val SMALL_FRAME_BUDGET = 4 * 1024 * 1024
    }

    private fun describe(error: Throwable): Exception =
        when (error) {
            is SSLPeerUnverifiedException -> RelayError.CertificateRejected(error.message ?: "no pinned key in the chain")
            is SSLException -> RelayError.CertificateRejected(error.message ?: "the TLS handshake failed")
            is UnknownHostException -> RelayError.Unreachable("its name did not resolve")
            is ConnectException, is NoRouteToHostException -> RelayError.Unreachable("no route to it")
            is SocketTimeoutException -> RelayError.Unreachable("it did not answer in time")
            is IOException -> IOException(error.message ?: "the connection to River Pilot failed", error)
            else -> RuntimeException(error)
        }
}
