package dev.cloudwind.core

import java.io.File
import java.io.OutputStream
import java.util.Base64
import java.util.concurrent.TimeUnit
import kotlin.test.AfterTest
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.jsonObject

/**
 * Throughput benchmark for docs/LAN_SPEED.md: the real [LanClient] against the real agent over TLS.
 * Skipped unless CLOUDWIND_BENCH_BIN (agent binary) and CLOUDWIND_BENCH_DATA (a folder with `big`, `mid` and
 * `small` subfolders of files) are set. CLOUDWIND_BENCH_HOST picks the address (default 127.0.0.1),
 * CLOUDWIND_BENCH_OUT a file the results are appended to, CLOUDWIND_BENCH_SETS which subfolders to run.
 */
class LanBench {
    private val bin = System.getenv("CLOUDWIND_BENCH_BIN")
    private val data = System.getenv("CLOUDWIND_BENCH_DATA")
    private val host = System.getenv("CLOUDWIND_BENCH_HOST") ?: "127.0.0.1"
    private val out = System.getenv("CLOUDWIND_BENCH_OUT")?.let(::File)
    private val sets = (System.getenv("CLOUDWIND_BENCH_SETS") ?: "big,mid,small").split(',')
    private var proc: Process? = null
    private lateinit var dir: File

    @AfterTest fun stop() {
        proc?.destroy(); proc?.waitFor(5, TimeUnit.SECONDS)
        if (::dir.isInitialized) dir.deleteRecursively()
    }

    private fun log(line: String) {
        println(line)
        out?.appendText(line + "\n")
    }

    private class Pc(val port: Int, val fp: String, val token: String, val recv: File, val outbox: File)

    private fun startPc(seed: (outboxDir: File) -> Unit = {}): Pc {
        dir = File(File(data).parentFile, "bench-pc").also { it.deleteRecursively(); it.mkdirs() }
        val cfg = File(dir, "c.json")
        ProcessBuilder(bin, "--config", cfg.path, "init", "--library", File(dir, "photos").path, "--inbox", File(dir, "inbox").also { it.mkdirs() }.path)
            .redirectErrorStream(true).start().waitFor()
        val recv = File(dir, "received")
        val obj = Json.parseToJsonElement(cfg.readText()).jsonObject.toMutableMap()
        obj["receive_dir"] = JsonPrimitive(recv.path)
        obj["files_dir"] = JsonPrimitive(File(dir, "files").path)
        cfg.writeText(JsonObject(obj).toString())
        val key = Base64.getUrlDecoder().decode((obj["key"] as JsonPrimitive).content)
        val outbox = File(dir, "state/outbox").also { it.mkdirs() }
        File(outbox, "phone-seen").writeBytes(ByteArray(0))
        seed(outbox)
        proc = ProcessBuilder(bin, "--config", cfg.path, "run", "--bind", host, "--port", "0", "--interval", "3600", "--no-ui", "--no-tray")
            .redirectErrorStream(true).start()
        val reader = proc!!.inputStream.bufferedReader()
        val line = reader.readLine() ?: error("agent printed nothing")
        Thread { try { reader.forEachLine { } } catch (_: Exception) {} }.apply { isDaemon = true }.start()
        val m = Regex("listening on [0-9.]+:(\\d+) \\(certificate ([0-9a-f]{64})\\)").find(line) ?: error("unexpected: $line")
        return Pc(m.groupValues[1].toInt(), m.groupValues[2], lanAuthToken(key), recv, outbox)
    }

    private fun files(set: String) = File(data, set).listFiles()!!.filter { it.isFile }.sortedBy { it.name }

    private fun mbs(bytes: Long, ns: Long) = bytes / 1e6 / (ns / 1e9)

    @Test
    fun bench() {
        if (bin.isNullOrEmpty() || data.isNullOrEmpty()) return
        log("# LanBench ${File(bin).name} host=$host")
        val pc = startPc()
        val lan = LanClient(host, pc.port, pc.fp, pc.token)
        check(lan.hello())
        run {
            // Request overhead: does the client reuse its TLS connection?
            val tiny = ByteArray(10) { 1 }
            val sha = Crypto.hex(java.security.MessageDigest.getInstance("SHA-256").digest(tiny))
            repeat(20) { lan.plan(listOf(LanPlanItem("w", sha, 10, delivery = "save"))) }
            var t = System.nanoTime()
            repeat(200) { lan.plan(listOf(LanPlanItem("w", sha, 10, delivery = "save"))) }
            val plan = (System.nanoTime() - t) / 200 / 1e6
            t = System.nanoTime()
            repeat(200) { i -> lan.send(sha, 10, 0, "w$i.bin", null, null, { tiny.inputStream() }, delivery = "quick") }
            val put = (System.nanoTime() - t) / 200 / 1e6
            log("request overhead: plan ${"%.2f".format(plan)} ms, 10-byte put ${"%.2f".format(put)} ms")
            pc.recv.deleteRecursively()
        }
        for (set in sets) {
            val fs = files(set)
            val total = fs.sumOf { it.length() }
            // The old Send-to-PC flow (SendRunner before docs/LAN_SPEED.md): hash, plan one item, PUT, per file, in order.
            var tHash = 0L; var tPlan = 0L; var tSend = 0L
            val t0 = System.nanoTime()
            for (f in fs) {
                var t = System.nanoTime()
                val (sha, size) = f.inputStream().buffered().use { Crypto.hash(it) }
                tHash += System.nanoTime() - t; t = System.nanoTime()
                val off = lan.plan(listOf(LanPlanItem(f.name, sha, size, delivery = "save"))).want.single().offset
                tPlan += System.nanoTime() - t; t = System.nanoTime()
                val r = lan.send(sha, size, off, f.name, null, null, { f.inputStream().buffered() }, delivery = "save")
                tSend += System.nanoTime() - t
                assertEquals(LanSend.Stored(false), r)
            }
            val all = System.nanoTime() - t0
            log(
                "cloudwind share-flow $set: ${fs.size} files ${"%.1f".format(total / 1e6)} MB in ${"%.3f".format(all / 1e9)}s = " +
                    "${"%.1f".format(mbs(total, all))} MB/s, ${"%.2f".format(all / 1e6 / fs.size)} ms/file " +
                    "(hash ${"%.2f".format(tHash / 1e6 / fs.size)}, plan ${"%.2f".format(tPlan / 1e6 / fs.size)}, put ${"%.2f".format(tSend / 1e6 / fs.size)} ms/file; " +
                    "put alone ${"%.1f".format(mbs(total, tSend))} MB/s)",
            )
            pc.recv.deleteRecursively()

            // The new flow: the hash comes from staging (not timed here), one plan for the batch, two streams.
            val shas = fs.map { f -> f.inputStream().use { Crypto.hash(it) }.first }
            val t1 = System.nanoTime()
            val plan = lan.plan(fs.mapIndexed { i, f -> LanPlanItem(f.name, shas[i], f.length(), delivery = "save") })
            check(plan.want.size == fs.size)
            val next = java.util.concurrent.atomic.AtomicInteger(0)
            val worker = Runnable {
                while (true) {
                    val i = next.getAndIncrement()
                    if (i >= fs.size) break
                    val f = fs[i]
                    val r = lan.send(shas[i], f.length(), 0, f.name, null, null, { f.inputStream() }, delivery = "save")
                    check(r == LanSend.Stored(false)) { "$r" }
                }
            }
            val other = Thread(worker).apply { start() }
            worker.run(); other.join()
            val all2 = System.nanoTime() - t1
            log(
                "cloudwind new-flow $set: ${fs.size} files ${"%.1f".format(total / 1e6)} MB in ${"%.3f".format(all2 / 1e9)}s = " +
                    "${"%.1f".format(mbs(total, all2))} MB/s, ${"%.2f".format(all2 / 1e6 / fs.size)} ms/file (1 plan, 2 streams)",
            )
            pc.recv.deleteRecursively()
        }
        stop()

        // PC -> phone: seed the outbox with the same files and download them all.
        for (set in sets) {
            val fs = files(set)
            val total = fs.sumOf { it.length() }
            val ids = fs.indices.map { "%032x".format(it + 1) }
            val pc2 = startPc { ob ->
                val now = System.currentTimeMillis() / 1000
                val items = fs.mapIndexed { i, f ->
                    java.nio.file.Files.createLink(File(ob, "${ids[i]}.data").toPath(), f.toPath())
                    """{"id":"${ids[i]}","kind":"file","name":"${f.name}","size":${f.length()},"mime":"application/octet-stream","text":null,"created":$now}"""
                }
                File(ob, "queue.json").writeText(items.joinToString(",", "[", "]"))
            }
            val lan2 = LanClient(host, pc2.port, pc2.fp, pc2.token)
            check(lan2.outbox(0).isNotEmpty()) // the listing is capped at 100 items
            val sink = object : OutputStream() {
                override fun write(b: Int) {}
                override fun write(b: ByteArray, off: Int, len: Int) {}
            }
            val t0 = System.nanoTime()
            var got = 0L
            for (id in ids) {
                val r = lan2.fetchOutbox(id, 0, { sink })
                got += (r as OutboxFetch.Done).total
            }
            val all = System.nanoTime() - t0
            assertEquals(total, got)
            log(
                "cloudwind outbox-download $set: ${fs.size} files ${"%.1f".format(total / 1e6)} MB in ${"%.3f".format(all / 1e9)}s = " +
                    "${"%.1f".format(mbs(total, all))} MB/s, ${"%.2f".format(all / 1e6 / fs.size)} ms/file",
            )
            stop()
        }
    }
}
