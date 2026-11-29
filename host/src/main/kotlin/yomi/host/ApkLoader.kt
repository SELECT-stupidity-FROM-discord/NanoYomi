package yomi.host

import com.android.apksig.ApkVerifier
import com.googlecode.d2j.dex.Dex2jar
import com.googlecode.d2j.dex.DexExceptionHandler
import com.googlecode.d2j.node.DexMethodNode
import com.googlecode.d2j.reader.MultiDexFileReader
import org.objectweb.asm.ClassReader
import org.objectweb.asm.ClassVisitor
import org.objectweb.asm.ClassWriter
import org.objectweb.asm.MethodVisitor
import org.objectweb.asm.Opcodes
import java.io.File
import java.io.FileOutputStream
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.nio.file.Files
import java.nio.file.StandardCopyOption
import java.security.MessageDigest
import java.util.zip.ZipEntry
import java.util.zip.ZipFile
import java.util.zip.ZipOutputStream

data class ExtensionManifest(val pkg: String, val classes: List<String>)

object ApkLoader {
    private const val CACHE_VERSION = "v4"

    fun verifySignature(apk: File, signingKey: String) {
        val result = ApkVerifier.Builder(apk)
            .setMinCheckedPlatformVersion(24)
            .build()
            .verify()
        if (!result.isVerified) {
            val errors = result.allErrors.joinToString("; ")
            throw SecurityException("APK signature verification failed: $errors")
        }
        val signers = result.signerCertificates.map { sha256(it.encoded) }.toSet()
        if (signers != setOf(signingKey.lowercase())) {
            throw SecurityException("signer $signers does not match $signingKey")
        }
    }

    fun readManifest(archive: File): ExtensionManifest {
        val bytes = ZipFile(archive).use { zf ->
            val entry = zf.getEntry("AndroidManifest.xml")
                ?: throw IllegalArgumentException("no AndroidManifest.xml")
            zf.getInputStream(entry).use { it.readAllBytes() }
        }
        return parseManifest(bytes)
    }

    fun parseManifest(bytes: ByteArray): ExtensionManifest {
        val trimmed = skipLeadingWhitespace(bytes)
        if (trimmed < bytes.size && bytes[trimmed] == '<'.code.toByte()) {
            return parseTextManifest(bytes.toString(Charsets.UTF_8))
        }
        return parseBinaryManifest(bytes)
    }

    fun convertToJar(apk: File, cacheDir: File): File {
        val hash = sha256(apk.readBytes())
        val dir = File(cacheDir, "apk-jars").apply { mkdirs() }
        val cached = File(dir, "$CACHE_VERSION-$hash.jar")
        if (cached.exists() && cached.length() > 0) return cached

        val dexTmp = File.createTempFile("apk-dex-", ".jar", dir)
        val mergedTmp = File.createTempFile("apk-merged-", ".jar", dir)
        try {
            val reader = MultiDexFileReader.open(apk.readBytes())
            Dex2jar.from(reader)
                .computeFrames(true)
                .dontSanitizeNames(true)
                .withExceptionHandler(object : DexExceptionHandler {
                    override fun handleFileException(e: Exception) {
                        System.err.println("dex2jar file warning (${apk.name}): ${e.message}")
                    }

                    override fun handleMethodTranslateException(
                        method: com.googlecode.d2j.Method,
                        methodNode: DexMethodNode,
                        mv: MethodVisitor,
                        e: Exception,
                    ) {
                        System.err.println("dex2jar method warning (${apk.name} $method): ${e.message}")
                    }
                })
                .to(dexTmp.toPath())

            mergeResources(dexTmp, apk, mergedTmp)
            Files.move(
                mergedTmp.toPath(),
                cached.toPath(),
                StandardCopyOption.REPLACE_EXISTING,
                StandardCopyOption.ATOMIC_MOVE,
            )
            return cached
        } finally {
            dexTmp.delete()
            mergedTmp.delete()
        }
    }

    fun patchJar(jar: File, cacheDir: File): File {
        val dir = File(cacheDir, "jar-patched").apply { mkdirs() }
        val cached = File(dir, "$CACHE_VERSION-${sha256(jar.readBytes())}.jar")
        if (cached.exists() && cached.length() > 0) return cached
        val tmp = File.createTempFile("jar-patch-", ".jar", dir)
        try {
            ZipOutputStream(FileOutputStream(tmp)).use { zos ->
                ZipFile(jar).use { zf ->
                    for (entry in zf.entries()) {
                        val upper = entry.name.uppercase()
                        // The patched classes no longer match the signature, which was checked before this.
                        if (entry.isDirectory || upper == "META-INF/MANIFEST.MF" || (upper.startsWith("META-INF/") && upper.substringAfterLast('.') in setOf("SF", "RSA", "DSA", "EC"))) continue
                        val raw = zf.getInputStream(entry).use { it.readAllBytes() }
                        zos.putNextEntry(ZipEntry(entry.name))
                        zos.write(if (entry.name.endsWith(".class")) patchRegexCalls(raw) else raw)
                        zos.closeEntry()
                    }
                }
            }
            Files.move(tmp.toPath(), cached.toPath(), StandardCopyOption.REPLACE_EXISTING, StandardCopyOption.ATOMIC_MOVE)
            return cached
        } finally {
            tmp.delete()
        }
    }

    private fun mergeResources(dexJar: File, apk: File, outJar: File) {
        val seen = HashSet<String>()
        ZipOutputStream(FileOutputStream(outJar)).use { zos ->
            ZipFile(dexJar).use { dzf ->
                for (entry in dzf.entries()) {
                    if (entry.isDirectory || !seen.add(entry.name)) continue
                    zos.putNextEntry(ZipEntry(entry.name))
                    val raw = dzf.getInputStream(entry).use { it.readAllBytes() }
                    zos.write(if (entry.name.endsWith(".class")) patchRegexCalls(raw) else raw)
                    zos.closeEntry()
                }
            }
            ZipFile(apk).use { azf ->
                for (entry in azf.entries()) {
                    if (entry.isDirectory || !shouldCopyResource(entry.name) || !seen.add(entry.name)) continue
                    zos.putNextEntry(ZipEntry(entry.name))
                    azf.getInputStream(entry).use { it.copyTo(zos) }
                    zos.closeEntry()
                }
            }
        }
    }

    private fun patchRegexCalls(bytecode: ByteArray): ByteArray {
        val reader = ClassReader(bytecode)
        var changed = false
        val writer = ClassWriter(reader, 0)
        reader.accept(
            object : ClassVisitor(Opcodes.ASM9, writer) {
                override fun visitMethod(
                    access: Int,
                    name: String?,
                    descriptor: String?,
                    signature: String?,
                    exceptions: Array<out String>?,
                ): MethodVisitor {
                    val mv = super.visitMethod(access, name, descriptor, signature, exceptions)
                    return object : MethodVisitor(Opcodes.ASM9, mv) {
                        override fun visitMethodInsn(
                            opcode: Int,
                            owner: String?,
                            mName: String?,
                            mDesc: String?,
                            isInterface: Boolean,
                        ) {
                            if (opcode == Opcodes.INVOKESTATIC && owner == "java/util/regex/Pattern" && mName == "compile" &&
                                (mDesc == "(Ljava/lang/String;)Ljava/util/regex/Pattern;" ||
                                    mDesc == "(Ljava/lang/String;I)Ljava/util/regex/Pattern;")
                            ) {
                                changed = true
                                super.visitMethodInsn(opcode, "yomi/host/RegexCompat", "compile", mDesc, false)
                                return
                            }
                            if (opcode == Opcodes.INVOKESPECIAL && owner == "kotlin/text/Regex" && mName == "<init>") {
                                if (mDesc == "(Ljava/lang/String;)V") {
                                    changed = true
                                    super.visitMethodInsn(
                                        Opcodes.INVOKESTATIC,
                                        "yomi/host/RegexCompat",
                                        "rewrite",
                                        "(Ljava/lang/String;)Ljava/lang/String;",
                                        false,
                                    )
                                } else if (mDesc == "(Ljava/lang/String;Lkotlin/text/RegexOption;)V" ||
                                    mDesc == "(Ljava/lang/String;Ljava/util/Set;)V"
                                ) {
                                    changed = true
                                    super.visitInsn(Opcodes.SWAP)
                                    super.visitMethodInsn(
                                        Opcodes.INVOKESTATIC,
                                        "yomi/host/RegexCompat",
                                        "rewrite",
                                        "(Ljava/lang/String;)Ljava/lang/String;",
                                        false,
                                    )
                                    super.visitInsn(Opcodes.SWAP)
                                }
                            }
                            super.visitMethodInsn(opcode, owner, mName, mDesc, isInterface)
                        }
                    }
                }
            },
            0,
        )
        return if (changed) writer.toByteArray() else bytecode
    }

    private fun shouldCopyResource(name: String): Boolean {
        if (name == "AndroidManifest.xml" || name == "resources.arsc") return false
        if (name.matches(Regex("""classes\d*\.dex"""))) return false
        if (name.startsWith("META-INF/")) {
            val upper = name.uppercase()
            if (upper == "META-INF/MANIFEST.MF" || upper.endsWith(".SF") || upper.endsWith(".RSA") ||
                upper.endsWith(".DSA") || upper.endsWith(".EC")
            ) return false
        }
        return true
    }

    private fun parseTextManifest(xml: String): ExtensionManifest {
        val pkg = Regex("""package="([^"]+)"""").find(xml)?.groupValues?.get(1) ?: ""
        val value = Regex("""android:name="tachiyomi\.(?:anime)?extension\.(?:class|factory)"\s+android:value="([^"]+)"""")
            .find(xml)?.groupValues?.get(1)
            ?: Regex("""android:value="([^"]+)"\s+android:name="tachiyomi\.(?:anime)?extension\.(?:class|factory)"""")
                .find(xml)?.groupValues?.get(1)
            ?: throw IllegalArgumentException("no extension class in manifest")
        return ExtensionManifest(pkg, resolveClasses(pkg, value))
    }

    private fun parseBinaryManifest(bytes: ByteArray): ExtensionManifest {
        val buf = ByteBuffer.wrap(bytes).order(ByteOrder.LITTLE_ENDIAN)
        if (bytes.size < 8) throw IllegalArgumentException("truncated AndroidManifest.xml")
        val rootType = buf.getShort(0).toInt() and 0xFFFF
        if (rootType != 0x0003) throw IllegalArgumentException("unsupported AndroidManifest.xml format: 0x${rootType.toString(16)}")
        val rootHeader = buf.getShort(2).toInt() and 0xFFFF
        val fileSize = minOf(buf.getInt(4), bytes.size)

        var strings: List<String> = emptyList()
        var pkg = ""
        var extClass: String? = null
        var extFactory: String? = null

        var pos = rootHeader
        while (pos + 8 <= fileSize) {
            val type = buf.getShort(pos).toInt() and 0xFFFF
            val headerSize = buf.getShort(pos + 2).toInt() and 0xFFFF
            val chunkSize = buf.getInt(pos + 4)
            if (chunkSize < 8 || pos + chunkSize > fileSize) break

            when (type) {
                0x0001 -> strings = readStringPool(bytes, buf, pos, chunkSize)
                0x0102 -> {
                    val extStart = pos + headerSize
                    if (extStart + 20 <= pos + chunkSize) {
                        val nameIdx = buf.getInt(extStart + 4)
                        val attrStart = buf.getShort(extStart + 8).toInt() and 0xFFFF
                        val attrSize = buf.getShort(extStart + 10).toInt() and 0xFFFF
                        val attrCount = buf.getShort(extStart + 12).toInt() and 0xFFFF
                        val tag = strings.getOrNull(nameIdx)
                        if (tag == "manifest" || tag == "meta-data") {
                            var metaName: String? = null
                            var metaValue: String? = null
                            for (i in 0 until attrCount) {
                                val a = extStart + attrStart + i * attrSize
                                if (a + 20 > pos + chunkSize) break
                                val attrName = strings.getOrNull(buf.getInt(a + 4)) ?: continue
                                val rawValIdx = buf.getInt(a + 8)
                                val dataType = buf.get(a + 15).toInt() and 0xFF
                                val data = buf.getInt(a + 16)
                                val value = when {
                                    rawValIdx >= 0 -> strings.getOrNull(rawValIdx)
                                    dataType == 0x03 -> strings.getOrNull(data)
                                    dataType == 0x10 || dataType == 0x11 -> data.toString()
                                    dataType == 0x12 -> (data != 0).toString()
                                    else -> null
                                }
                                if (tag == "manifest" && attrName == "package" && value != null) {
                                    pkg = value
                                } else if (tag == "meta-data") {
                                    if (attrName == "name") metaName = value
                                    if (attrName == "value") metaValue = value
                                }
                            }
                            if (tag == "meta-data" && metaValue != null) {
                                if (metaName == "tachiyomi.animeextension.class" || metaName == "tachiyomi.extension.class") {
                                    extClass = metaValue
                                }
                                if (metaName == "tachiyomi.animeextension.factory" || metaName == "tachiyomi.extension.factory") {
                                    extFactory = metaValue
                                }
                            }
                        }
                    }
                }
            }
            pos += chunkSize
        }

        val entry = extClass ?: extFactory
            ?: throw IllegalArgumentException("no tachiyomi.extension.class in manifest")
        return ExtensionManifest(pkg, resolveClasses(pkg, entry))
    }

    private fun readStringPool(bytes: ByteArray, buf: ByteBuffer, chunkStart: Int, chunkSize: Int): List<String> {
        val stringCount = buf.getInt(chunkStart + 8)
        val flags = buf.getInt(chunkStart + 16)
        val stringsStart = buf.getInt(chunkStart + 20)
        val isUtf8 = (flags and 0x100) != 0
        val offsetsBase = chunkStart + 28
        val dataBase = chunkStart + stringsStart
        val chunkEnd = chunkStart + chunkSize
        val out = ArrayList<String>(stringCount)
        for (i in 0 until stringCount) {
            val strPos = dataBase + buf.getInt(offsetsBase + i * 4)
            if (strPos < 0 || strPos >= chunkEnd) {
                out.add("")
                continue
            }
            if (isUtf8) {
                var p = strPos
                if (p < chunkEnd && (bytes[p].toInt() and 0x80) != 0) p += 2 else p += 1
                var byteLen = 0
                if (p < chunkEnd) {
                    val b0 = bytes[p].toInt() and 0xFF
                    if ((b0 and 0x80) != 0 && p + 1 < chunkEnd) {
                        byteLen = ((b0 and 0x7F) shl 8) or (bytes[p + 1].toInt() and 0xFF)
                        p += 2
                    } else {
                        byteLen = b0
                        p += 1
                    }
                }
                val end = minOf(p + byteLen, chunkEnd)
                out.add(String(bytes, p, maxOf(0, end - p), Charsets.UTF_8))
            } else {
                var p = strPos
                var charLen = 0
                if (p + 2 <= chunkEnd) {
                    val u0 = buf.getShort(p).toInt() and 0xFFFF
                    if ((u0 and 0x8000) != 0 && p + 4 <= chunkEnd) {
                        charLen = ((u0 and 0x7FFF) shl 16) or (buf.getShort(p + 2).toInt() and 0xFFFF)
                        p += 4
                    } else {
                        charLen = u0
                        p += 2
                    }
                }
                val end = minOf(p + charLen * 2, chunkEnd)
                out.add(String(bytes, p, maxOf(0, end - p), Charsets.UTF_16LE))
            }
        }
        return out
    }

    private fun resolveClasses(pkg: String, value: String): List<String> =
        value.split(';').map { it.trim() }.filter { it.isNotEmpty() }.map {
            if (it.startsWith(".")) pkg + it else it
        }

    private fun skipLeadingWhitespace(bytes: ByteArray): Int {
        var i = 0
        if (bytes.size >= 3 && bytes[0] == 0xEF.toByte() && bytes[1] == 0xBB.toByte() && bytes[2] == 0xBF.toByte()) {
            i = 3
        }
        while (i < bytes.size && bytes[i].toInt().toChar().isWhitespace()) i++
        return i
    }

    private fun sha256(b: ByteArray) =
        MessageDigest.getInstance("SHA-256").digest(b).joinToString("") { "%02x".format(it) }
}
