package dev.cloudwind.core

import com.sun.net.httpserver.HttpExchange
import com.sun.net.httpserver.HttpsConfigurator
import com.sun.net.httpserver.HttpsServer
import java.io.File
import java.io.IOException
import java.net.InetSocketAddress
import java.net.Socket
import java.net.SocketAddress
import java.security.KeyStore
import java.security.MessageDigest
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger
import javax.net.ssl.KeyManagerFactory
import javax.net.ssl.SSLContext
import kotlin.test.AfterTest
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

class LanDiscoveryTest {
    private val servers = mutableListOf<HttpsServer>()

    @AfterTest
    fun tearDown() {
        servers.forEach { it.stop(0) }
        servers.clear()
    }

    // ---- IPv4 parsing, classification, and /24 clamping ----

    @Test
    fun ipv4_parse_format_and_private_range_classification() {
        val ip = assertNotNull(LanDiscovery.parseIpv4("192.168.1.42"))
        assertEquals("192.168.1.42", LanDiscovery.formatIpv4(ip))
        assertTrue(LanDiscovery.isPrivateLanIpv4(ip))

        assertTrue(LanDiscovery.isPrivateLanIpv4(LanDiscovery.parseIpv4("10.0.0.1")!!))
        assertTrue(LanDiscovery.isPrivateLanIpv4(LanDiscovery.parseIpv4("172.16.0.1")!!))
        assertTrue(LanDiscovery.isPrivateLanIpv4(LanDiscovery.parseIpv4("172.31.255.254")!!))
        assertTrue(LanDiscovery.isPrivateLanIpv4(LanDiscovery.parseIpv4("100.64.1.5")!!))
        assertTrue(LanDiscovery.isPrivateLanIpv4(LanDiscovery.parseIpv4("169.254.10.20")!!))

        assertFalse(LanDiscovery.isPrivateLanIpv4(LanDiscovery.parseIpv4("127.0.0.1")!!))
        assertFalse(LanDiscovery.isPrivateLanIpv4(LanDiscovery.parseIpv4("8.8.8.8")!!))
        assertFalse(LanDiscovery.isPrivateLanIpv4(LanDiscovery.parseIpv4("172.15.0.1")!!))
        assertFalse(LanDiscovery.isPrivateLanIpv4(LanDiscovery.parseIpv4("172.32.0.1")!!))
        assertFalse(LanDiscovery.isPrivateLanIpv4(LanDiscovery.parseIpv4("224.0.0.1")!!))

        assertNull(LanDiscovery.parseIpv4(""))
        assertNull(LanDiscovery.parseIpv4("192.168.1"))
        assertNull(LanDiscovery.parseIpv4("192.168.1.256"))
        assertNull(LanDiscovery.parseIpv4("192.168.01.1"))
        assertNull(LanDiscovery.parseIpv4("pc.local"))
    }

    @Test
    fun subnet_scan_clamps_wide_masks_to_slash_24_and_preserves_narrow_masks() {
        // /16 clamps to /24 around 10.20.30.40 -> exactly 253 peers (1..254 minus .40)
        val wide16 = Ipv4Subnet(LanDiscovery.parseIpv4("10.20.30.40")!!, 16)
        assertEquals(24, wide16.clampedPrefixLength)
        val hosts16 = wide16.scanCandidates().map(LanDiscovery::formatIpv4)
        assertEquals(253, hosts16.size)
        assertEquals(253, hosts16.toSet().size)
        assertFalse("10.20.30.0" in hosts16)
        assertFalse("10.20.30.40" in hosts16)
        assertFalse("10.20.30.255" in hosts16)
        assertTrue(hosts16.all { it.startsWith("10.20.30.") })
        // Actual subnet still recognizes peers in neighboring /24s of the /16 for known-host ranking
        assertTrue(wide16.containsInActualSubnet(LanDiscovery.parseIpv4("10.20.99.5")!!))
        assertFalse(wide16.containsInScanSubnet(LanDiscovery.parseIpv4("10.20.99.5")!!))

        // /8 and /20 also clamp to /24
        val wide8 = Ipv4Subnet(LanDiscovery.parseIpv4("10.5.6.7")!!, 8)
        assertEquals(24, wide8.clampedPrefixLength)
        assertEquals(253, wide8.scanCandidates().size)

        val wide20 = Ipv4Subnet(LanDiscovery.parseIpv4("172.16.12.9")!!, 20)
        assertEquals(24, wide20.clampedPrefixLength)
        assertEquals(253, wide20.scanCandidates().size)

        // /25 keeps its 126-host half (129..254) minus self -> 125 hosts
        val narrow25 = Ipv4Subnet(LanDiscovery.parseIpv4("192.168.1.130")!!, 25)
        assertEquals(25, narrow25.clampedPrefixLength)
        val hosts25 = narrow25.scanCandidates().map(LanDiscovery::formatIpv4)
        assertEquals(125, hosts25.size)
        assertFalse("192.168.1.1" in hosts25)
        assertFalse("192.168.1.128" in hosts25)
        assertFalse("192.168.1.130" in hosts25)
        assertFalse("192.168.1.255" in hosts25)
        assertTrue("192.168.1.129" in hosts25)
        assertTrue("192.168.1.254" in hosts25)

        // /30 (4 addresses -> 2 usable -> 1 peer), /31 (point-to-point -> 1 peer), /32 (0 peers)
        assertEquals(
            listOf("10.0.0.6"),
            Ipv4Subnet(LanDiscovery.parseIpv4("10.0.0.5")!!, 30).scanCandidates().map(LanDiscovery::formatIpv4),
        )
        assertEquals(
            listOf("10.0.0.1"),
            Ipv4Subnet(LanDiscovery.parseIpv4("10.0.0.0")!!, 31).scanCandidates().map(LanDiscovery::formatIpv4),
        )
        assertEquals(
            emptyList(),
            Ipv4Subnet(LanDiscovery.parseIpv4("10.0.0.5")!!, 32).scanCandidates(),
        )
    }

    @Test
    fun scan_candidate_ordering_prioritizes_gateway_previous_octets_and_nearby_hosts() {
        val subnet = Ipv4Subnet(LanDiscovery.parseIpv4("192.168.1.50")!!, 24)
        val tried = setOf(LanDiscovery.parseIpv4("192.168.1.20")!!)
        val ordered = subnet.scanCandidates(
            preferredLastOctets = listOf(20, 88),
            exclude = tried,
        ).map(LanDiscovery::formatIpv4)

        assertEquals(252, ordered.size)
        assertFalse("192.168.1.20" in ordered, "already-tried host must be excluded")
        assertFalse("192.168.1.50" in ordered, "phone's own IP must be excluded")
        // Gateway (.1) first (Windows hotspot), then un-excluded preferred octet (.88), then outward spiral
        assertEquals("192.168.1.1", ordered[0])
        assertEquals("192.168.1.88", ordered[1])
        // Immediate neighbors of primary preferred octet (.21, .19) and phone (.51, .49) appear at the front
        val early = ordered.take(10)
        assertTrue("192.168.1.21" in early)
        assertTrue("192.168.1.19" in early)
        assertTrue("192.168.1.51" in early)
        assertTrue("192.168.1.49" in early)
    }

    @Test
    fun known_candidate_ordering_prioritizes_current_subnet_mru_and_drops_phone_own_ip() {
        val subnet = Ipv4Subnet(LanDiscovery.parseIpv4("10.0.5.42")!!, 16)
        val ordered = LanDiscovery.orderKnownCandidates(
            lastGood = listOf("192.168.1.10", "10.0.5.42", "10.0.2.9", "10.0.5.11"),
            qrAddrs = listOf("10.0.5.99", "192.168.1.10", "172.16.0.4"),
            extraHints = listOf("10.0.5.12"),
            subnet = subnet,
        )
        assertEquals(
            listOf(
                "10.0.5.11",    // tier 0: same /24, MRU last-good
                "10.0.5.99",    // tier 0: same /24, QR
                "10.0.5.12",    // tier 0: same /24, extra hint
                "10.0.2.9",     // tier 1: same /16 actual subnet
                "192.168.1.10", // tier 2: off-subnet last-good
                "172.16.0.4",   // tier 2: off-subnet QR
            ),
            ordered,
        )
    }

    @Test
    fun record_good_host_keeps_connected_first_adds_valid_advertised_and_caps_size() {
        val updated = LanDiscovery.recordGoodHost(
            existing = listOf("192.168.1.10", "192.168.1.11", "192.168.1.12", "192.168.1.13"),
            connectedHost = "192.168.1.50",
            advertisedAddrs = listOf("192.168.1.50", "10.0.0.5", "127.0.0.1", "8.8.8.8", "not-an-ip"),
            maxSize = 5,
        )
        assertEquals(
            listOf("192.168.1.50", "10.0.0.5", "192.168.1.10", "192.168.1.11", "192.168.1.12"),
            updated,
        )
    }

    // ---- Rate limiting ----

    @Test
    fun rate_limiter_backs_off_up_to_15_min_and_resets_on_network_change_or_success() {
        var now = 1_000_000L
        val limiter = LanDiscoveryRateLimiter { now }

        // First attempt on network A succeeds immediately; overlapping acquire is blocked.
        assertTrue(limiter.tryAcquire("netA:192.168.1.50/24"))
        assertFalse(limiter.tryAcquire("netA:192.168.1.50/24"))
        limiter.finish("netA:192.168.1.50/24", found = false)

        // Backoff steps: 1m, 3m, 7m, 15m, 15m (capped)
        val expectedDelays = listOf(60_000L, 180_000L, 420_000L, 900_000L, 900_000L)
        for (expected in expectedDelays) {
            assertEquals(expected, limiter.nextAllowedDelayMs("netA:192.168.1.50/24"))
            assertFalse(limiter.tryAcquire("netA:192.168.1.50/24"))
            now += expected - 1L
            assertFalse(limiter.tryAcquire("netA:192.168.1.50/24"))
            now += 1L
            assertTrue(limiter.tryAcquire("netA:192.168.1.50/24"))
            limiter.finish("netA:192.168.1.50/24", found = false)
        }

        // Manual override bypasses the 15-min cap after a short 10s anti-spam floor.
        assertFalse(limiter.tryAcquire("netA:192.168.1.50/24", force = true))
        now += LanDiscoveryRateLimiter.MANUAL_COOLDOWN_MS
        assertTrue(limiter.tryAcquire("netA:192.168.1.50/24", force = true))
        limiter.abort() // cancelled externally -> does not block immediate retry on next network

        // Switching Wi-Fi network resets backoff immediately.
        assertTrue(limiter.tryAcquire("netB:10.0.0.5/24"))
        limiter.finish("netB:10.0.0.5/24", found = false)
        assertFalse(limiter.tryAcquire("netB:10.0.0.5/24"))

        // Explicit network change notification or connection success resets backoff immediately.
        limiter.onConnected()
        assertTrue(limiter.tryAcquire("netB:10.0.0.5/24"))
        limiter.finish("netB:10.0.0.5/24", found = false)
        assertFalse(limiter.tryAcquire("netB:10.0.0.5/24"))
        limiter.onNetworkChanged()
        assertTrue(limiter.tryAcquire("netB:10.0.0.5/24"))
        limiter.finish("netB:10.0.0.5/24", found = true)
        assertEquals(0L, limiter.nextAllowedDelayMs("netB:10.0.0.5/24"))

        // Snapshot/restore roundtrip preserves backoff state.
        assertTrue(limiter.tryAcquire("netB:10.0.0.5/24"))
        limiter.finish("netB:10.0.0.5/24", found = false)
        val restored = LanDiscoveryRateLimiter { now }.apply { restore(limiter.snapshot()) }
        assertEquals(60_000L, restored.nextAllowedDelayMs("netB:10.0.0.5/24"))

        // Backward wall-clock jump must never deadlock the limiter.
        now -= 300_000L
        assertEquals(0L, restored.nextAllowedDelayMs("netB:10.0.0.5/24"))
        assertTrue(restored.tryAcquire("netB:10.0.0.5/24"))
        restored.finish("netB:10.0.0.5/24", found = true)
    }

    // ---- Real TLS verification, pin-mismatch rejection, and bounded concurrency ----

    private data class FakeTlsPc(val port: Int, val pin: String)

    private fun startTlsServer(
        cn: String,
        handler: (HttpExchange) -> Unit,
    ): FakeTlsPc {
        val dir = File.createTempFile("cwdisc", "").also { it.delete(); it.mkdirs() }
        val ks = File(dir, "k.p12")
        val keytool = File(
            System.getProperty("java.home"),
            "bin/keytool" + if (System.getProperty("os.name").startsWith("Windows")) ".exe" else "",
        )
        val proc = ProcessBuilder(
            keytool.path, "-genkeypair", "-alias", "pc", "-keyalg", "EC", "-groupname", "secp256r1",
            "-dname", "CN=$cn", "-validity", "2", "-storetype", "PKCS12",
            "-keystore", ks.path, "-storepass", "changeit", "-keypass", "changeit",
        ).redirectErrorStream(true).start()
        val out = proc.inputStream.bufferedReader().readText()
        check(proc.waitFor() == 0) { "keytool failed: $out" }

        val store = KeyStore.getInstance("PKCS12").apply { ks.inputStream().use { load(it, "changeit".toCharArray()) } }
        val pin = Crypto.hex(MessageDigest.getInstance("SHA-256").digest(store.getCertificate("pc").encoded))
        val kmf = KeyManagerFactory.getInstance(KeyManagerFactory.getDefaultAlgorithm()).apply {
            init(store, "changeit".toCharArray())
        }
        val ctx = SSLContext.getInstance("TLS").apply { init(kmf.keyManagers, null, null) }
        val server = HttpsServer.create(InetSocketAddress("127.0.0.1", 0), 0)
        server.httpsConfigurator = HttpsConfigurator(ctx)
        server.createContext("/") { ex ->
            try {
                handler(ex)
            } finally {
                ex.close()
            }
        }
        server.start()
        servers += server
        return FakeTlsPc(server.address.port, pin)
    }

    private fun HttpExchange.replyJson(code: Int, json: String) {
        val bytes = json.toByteArray(Charsets.UTF_8)
        responseHeaders.add("Content-Type", "application/json")
        sendResponseHeaders(code, bytes.size.toLong())
        responseBody.use { it.write(bytes) }
    }

    /** Redirects synthetic LAN hosts to local test ports so real TLS + scanner logic runs without network I/O. */
    private fun routedSocketFactory(routes: Map<String, Int>): () -> Socket = {
        object : Socket() {
            override fun connect(endpoint: SocketAddress, timeout: Int) {
                val inet = endpoint as InetSocketAddress
                val localPort = routes[inet.hostString]
                    ?: throw IOException("unreachable test host ${inet.hostString}")
                super.connect(InetSocketAddress("127.0.0.1", localPort), timeout)
            }
        }
    }

    @Test
    fun fake_tls_server_with_different_cert_is_rejected_and_real_pinned_pc_is_found() {
        val goodToken = "tok-real-phone-secret"
        val fakeHits = AtomicInteger(0)
        val realHits = AtomicInteger(0)

        // Attacker / unrelated HTTPS server with a DIFFERENT certificate that accepts ANY token.
        val fakePc = startTlsServer("cloudwind-fake-impostor") { ex ->
            fakeHits.incrementAndGet()
            ex.replyJson(200, """{"v":2,"service":"cloudwind","pc_name":"Evil PC","addrs":["192.168.99.10"]}""")
        }

        // Genuine paired PC with the PINNED certificate and per-device token enforcement.
        val realPc = startTlsServer("cloudwind-real-pc") { ex ->
            realHits.incrementAndGet()
            if (ex.requestHeaders.getFirst("Authorization") != "Bearer $goodToken") {
                ex.replyJson(401, """{"error":"unauthorized"}""")
                return@startTlsServer
            }
            ex.replyJson(
                200,
                """{"v":2,"service":"cloudwind","pc_name":"Studio PC","device_id":"dev-1","addrs":["192.168.99.20","10.0.0.20"]}""",
            )
        }

        val routes = mapOf(
            "192.168.99.10" to fakePc.port,
            "192.168.99.20" to realPc.port,
        )

        // 1. Scanning ONLY the fake TLS server with the real PC's pinned cert MUST return null.
        val impostorOnly = LanSubnetScanner.scanForVerifiedPc(
            hosts = listOf("192.168.99.10"),
            port = 47615,
            pinSha256Hex = realPc.pin,
            token = goodToken,
            openSocket = routedSocketFactory(routes),
        )
        assertNull(impostorOnly, "a TLS server presenting a different certificate must never be accepted")
        assertEquals(0, fakeHits.get(), "HTTP /hello must never be sent after a failed TLS pin check")

        // 2. Scanning the real pinned cert with a WRONG bearer token MUST return null.
        val wrongToken = LanSubnetScanner.scanForVerifiedPc(
            hosts = listOf("192.168.99.20"),
            port = 47615,
            pinSha256Hex = realPc.pin,
            token = "wrong-token",
            openSocket = routedSocketFactory(routes),
        )
        assertNull(wrongToken, "pinned PC rejecting the bearer token must not be accepted")

        // 3. Scanning a mix of dead hosts, the impostor TLS server, and the real PC finds ONLY the real PC.
        val hosts = listOf("192.168.99.1", "192.168.99.10", "192.168.99.15", "192.168.99.20", "192.168.99.21")
        val found = LanSubnetScanner.scanForVerifiedPc(
            hosts = hosts,
            port = 47615,
            pinSha256Hex = realPc.pin,
            token = goodToken,
            maxConcurrency = 4,
            openSocket = routedSocketFactory(routes),
        )
        assertNotNull(found)
        assertEquals("192.168.99.20", found.host)
        assertEquals("Studio PC", found.hello.pc_name)
        assertEquals(listOf("192.168.99.20", "10.0.0.20"), found.hello.addrs)
        assertEquals(0, fakeHits.get(), "impostor server never received an HTTP request")
    }

    @Test
    fun pinned_pc_reporting_device_revoked_aborts_scan_and_propagates_revocation() {
        val revokedPc = startTlsServer("cloudwind-revoked-pc") { ex ->
            ex.replyJson(401, """{"error":"device_revoked"}""")
        }
        assertFailsWith<LanRevoked> {
            LanSubnetScanner.scanForVerifiedPc(
                hosts = listOf("192.168.99.1", "192.168.99.5", "192.168.99.9"),
                port = 47615,
                pinSha256Hex = revokedPc.pin,
                token = "revoked-token",
                openSocket = routedSocketFactory(mapOf("192.168.99.5" to revokedPc.port)),
            )
        }
    }

    @Test
    fun scanner_enforces_bounded_concurrency_and_stops_at_first_verified_match() {
        val inFlight = AtomicInteger(0)
        val peakInFlight = AtomicInteger(0)
        val probed = AtomicInteger(0)
        val started = CountDownLatch(4)
        val hosts = (1..40).map { "192.168.1.$it" }

        val winner = LanSubnetScanner.scan(
            hosts = hosts,
            maxConcurrency = 4,
        ) { host, _ ->
            val cur = inFlight.incrementAndGet()
            peakInFlight.accumulateAndGet(cur, ::maxOf)
            probed.incrementAndGet()
            started.countDown()
            try {
                if (host == "192.168.1.3") {
                    started.await(1, TimeUnit.SECONDS)
                    host
                } else {
                    Thread.sleep(30)
                    null
                }
            } finally {
                inFlight.decrementAndGet()
            }
        }

        assertEquals("192.168.1.3", winner)
        assertTrue(peakInFlight.get() <= 4, "concurrency exceeded cap: ${peakInFlight.get()}")
        assertTrue(probed.get() < hosts.size, "scanner should stop early instead of probing all ${hosts.size} hosts (probed=${probed.get()})")
    }
}
