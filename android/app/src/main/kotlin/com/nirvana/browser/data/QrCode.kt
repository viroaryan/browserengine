package com.nirvana.browser.data

/**
 * A QR code for a page's address, drawn by the share sheet. Byte mode, error correction level
 * M (about 15% of the code can be covered or scuffed and it still scans), the smallest version
 * from 1 to 40 that fits, and the mask with the lowest penalty score (or a given one).
 *
 * [modules] is row-major, true for a dark module; the code has no quiet zone of its own.
 */
class QrCode private constructor(val version: Int, val size: Int, val mask: Int, private val modules: BooleanArray) {

    fun isDark(x: Int, y: Int): Boolean = x in 0 until size && y in 0 until size && modules[y * size + x]

    companion object {
        // Error correction level M, versions 1..40: codewords per block and block count.
        private val EC_PER_BLOCK = intArrayOf(
            10, 16, 26, 18, 24, 16, 18, 22, 22, 26, 30, 22, 22, 24, 24, 28, 28, 26, 26, 26,
            26, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28
        )
        private val BLOCKS = intArrayOf(
            1, 1, 1, 2, 2, 4, 4, 4, 5, 5, 5, 8, 9, 9, 10, 10, 11, 13, 14, 16,
            17, 17, 18, 20, 21, 23, 25, 26, 28, 29, 31, 33, 35, 37, 38, 40, 43, 45, 47, 49
        )

        /** Encodes [text] as UTF-8; null when it's too long for a QR code (over 2331 bytes). */
        fun encode(text: String, forcedMask: Int = -1): QrCode? {
            val data = text.toByteArray(Charsets.UTF_8)
            var version = 1
            while (true) {
                val capacityBits = dataCodewords(version) * 8
                val lenBits = if (version <= 9) 8 else 16
                if (4 + lenBits + data.size * 8 <= capacityBits) break
                version++
                if (version > 40) return null
            }
            val lenBits = if (version <= 9) 8 else 16
            val capacityBits = dataCodewords(version) * 8
            val bits = BitBuffer()
            bits.append(0b0100, 4)
            bits.append(data.size, lenBits)
            for (b in data) bits.append(b.toInt() and 0xFF, 8)
            bits.append(0, minOf(4, capacityBits - bits.size))
            bits.append(0, (8 - bits.size % 8) % 8)
            var pad = 0xEC
            while (bits.size < capacityBits) {
                bits.append(pad, 8)
                pad = pad xor 0xEC xor 0x11
            }
            val codewords = ByteArray(bits.size / 8)
            for (i in bits.indices) if (bits[i]) codewords[i ushr 3] = (codewords[i ushr 3].toInt() or (1 shl (7 - (i and 7)))).toByte()
            val all = interleaveWithEc(version, codewords)

            val size = version * 4 + 17
            val m = Matrix(size)
            m.drawFunctionPatterns(version)
            m.drawCodewords(all)

            val best = if (forcedMask in 0..7) forcedMask else (0..7).minByOrNull { k ->
                val t = m.copy()
                t.applyMask(k)
                t.drawFormat(k)
                t.penalty()
            } ?: 0
            m.applyMask(best)
            m.drawFormat(best)
            return QrCode(version, size, best, m.dark)
        }

        private fun rawModules(ver: Int): Int {
            var result = (16 * ver + 128) * ver + 64
            if (ver >= 2) {
                val numAlign = ver / 7 + 2
                result -= (25 * numAlign - 10) * numAlign - 55
                if (ver >= 7) result -= 36
            }
            return result
        }

        private fun dataCodewords(ver: Int): Int =
            rawModules(ver) / 8 - EC_PER_BLOCK[ver - 1] * BLOCKS[ver - 1]

        private fun interleaveWithEc(ver: Int, data: ByteArray): ByteArray {
            val numBlocks = BLOCKS[ver - 1]
            val ecLen = EC_PER_BLOCK[ver - 1]
            val rawCodewords = rawModules(ver) / 8
            val numShort = numBlocks - rawCodewords % numBlocks
            val shortLen = rawCodewords / numBlocks
            val divisor = rsDivisor(ecLen)
            val blocks = ArrayList<ByteArray>()
            var k = 0
            for (i in 0 until numBlocks) {
                val datLen = shortLen - ecLen + if (i < numShort) 0 else 1
                val dat = data.copyOfRange(k, k + datLen)
                k += datLen
                val ec = rsRemainder(dat, divisor)
                val block = ByteArray(shortLen + 1)
                // Short blocks leave a gap at shortLen - ecLen, skipped when interleaving.
                System.arraycopy(dat, 0, block, 0, dat.size)
                System.arraycopy(ec, 0, block, shortLen + 1 - ecLen, ecLen)
                blocks.add(block)
            }
            val result = ByteArray(rawCodewords)
            var n = 0
            for (i in 0..shortLen) {
                for (j in 0 until numBlocks) {
                    if (i != shortLen - ecLen || j >= numShort) {
                        result[n++] = blocks[j][i]
                    }
                }
            }
            return result
        }

        private fun gfMul(x: Int, y: Int): Int {
            var z = 0
            for (i in 7 downTo 0) {
                z = (z shl 1) xor ((z ushr 7) * 0x11D)
                z = z xor (((y ushr i) and 1) * x)
            }
            return z and 0xFF
        }

        private fun rsDivisor(degree: Int): IntArray {
            val result = IntArray(degree)
            result[degree - 1] = 1
            var root = 1
            for (i in 0 until degree) {
                for (j in 0 until degree) {
                    result[j] = gfMul(result[j], root)
                    if (j + 1 < degree) result[j] = result[j] xor result[j + 1]
                }
                root = gfMul(root, 0x02)
            }
            return result
        }

        private fun rsRemainder(data: ByteArray, divisor: IntArray): ByteArray {
            val result = IntArray(divisor.size)
            for (b in data) {
                val factor = (b.toInt() and 0xFF) xor result[0]
                System.arraycopy(result, 1, result, 0, result.size - 1)
                result[result.size - 1] = 0
                for (i in result.indices) result[i] = result[i] xor gfMul(divisor[i], factor)
            }
            return ByteArray(result.size) { result[it].toByte() }
        }
    }

    private class BitBuffer {
        private val bits = ArrayList<Boolean>()
        val size: Int get() = bits.size
        val indices: IntRange get() = bits.indices
        operator fun get(i: Int): Boolean = bits[i]
        fun append(value: Int, len: Int) {
            for (i in len - 1 downTo 0) bits.add(((value ushr i) and 1) != 0)
        }
    }

    private class Matrix(val size: Int) {
        val dark = BooleanArray(size * size)
        val isFunction = BooleanArray(size * size)

        fun copy(): Matrix {
            val c = Matrix(size)
            dark.copyInto(c.dark)
            isFunction.copyInto(c.isFunction)
            return c
        }

        fun set(x: Int, y: Int, on: Boolean) {
            dark[y * size + x] = on
            isFunction[y * size + x] = true
        }

        fun get(x: Int, y: Int) = dark[y * size + x]

        fun drawFunctionPatterns(ver: Int) {
            for (i in 0 until size) {
                set(6, i, i % 2 == 0)
                set(i, 6, i % 2 == 0)
            }
            finder(3, 3)
            finder(size - 4, 3)
            finder(3, size - 4)
            val align = alignmentPositions(ver)
            val n = align.size
            for (i in 0 until n) for (j in 0 until n) {
                if (!(i == 0 && j == 0 || i == 0 && j == n - 1 || i == n - 1 && j == 0)) alignment(align[i], align[j])
            }
            drawFormat(0) // reserves the format areas; redrawn with the real mask
            drawVersion(ver)
        }

        private fun finder(cx: Int, cy: Int) {
            for (dy in -4..4) for (dx in -4..4) {
                val dist = maxOf(Math.abs(dx), Math.abs(dy))
                val x = cx + dx
                val y = cy + dy
                if (x in 0 until size && y in 0 until size) set(x, y, dist != 2 && dist != 4)
            }
        }

        private fun alignment(cx: Int, cy: Int) {
            for (dy in -2..2) for (dx in -2..2) set(cx + dx, cy + dy, maxOf(Math.abs(dx), Math.abs(dy)) != 1)
        }

        private fun alignmentPositions(ver: Int): IntArray {
            if (ver == 1) return IntArray(0)
            val num = ver / 7 + 2
            val step = if (ver == 32) 26 else (ver * 4 + num * 2 + 1) / (num * 2 - 2) * 2
            val result = IntArray(num)
            result[0] = 6
            var pos = size - 7
            for (i in num - 1 downTo 1) {
                result[i] = pos
                pos -= step
            }
            return result
        }

        fun drawFormat(mask: Int) {
            // Level M's format bits are 00.
            val data = mask
            var rem = data
            for (i in 0 until 10) rem = (rem shl 1) xor ((rem ushr 9) * 0x537)
            val bits = ((data shl 10) or rem) xor 0x5412
            fun bit(i: Int) = ((bits ushr i) and 1) != 0
            for (i in 0..5) set(8, i, bit(i))
            set(8, 7, bit(6))
            set(8, 8, bit(7))
            set(7, 8, bit(8))
            for (i in 9 until 15) set(14 - i, 8, bit(i))
            for (i in 0 until 8) set(size - 1 - i, 8, bit(i))
            for (i in 8 until 15) set(8, size - 15 + i, bit(i))
            set(8, size - 8, true)
        }

        private fun drawVersion(ver: Int) {
            if (ver < 7) return
            var rem = ver
            for (i in 0 until 12) rem = (rem shl 1) xor ((rem ushr 11) * 0x1F25)
            val bits = (ver shl 12) or rem
            for (i in 0 until 18) {
                val b = ((bits ushr i) and 1) != 0
                val a = size - 11 + i % 3
                val c = i / 3
                set(a, c, b)
                set(c, a, b)
            }
        }

        fun drawCodewords(data: ByteArray) {
            var i = 0
            var right = size - 1
            while (right >= 1) {
                if (right == 6) right = 5
                for (vert in 0 until size) {
                    for (j in 0..1) {
                        val x = right - j
                        val upward = ((right + 1) and 2) == 0
                        val y = if (upward) size - 1 - vert else vert
                        if (!isFunction[y * size + x] && i < data.size * 8) {
                            dark[y * size + x] = ((data[i ushr 3].toInt() ushr (7 - (i and 7))) and 1) != 0
                            i++
                        }
                    }
                }
                right -= 2
            }
        }

        fun applyMask(mask: Int) {
            for (y in 0 until size) for (x in 0 until size) {
                val invert = when (mask) {
                    0 -> (x + y) % 2 == 0
                    1 -> y % 2 == 0
                    2 -> x % 3 == 0
                    3 -> (x + y) % 3 == 0
                    4 -> (x / 3 + y / 2) % 2 == 0
                    5 -> x * y % 2 + x * y % 3 == 0
                    6 -> (x * y % 2 + x * y % 3) % 2 == 0
                    else -> ((x + y) % 2 + x * y % 3) % 2 == 0
                }
                val idx = y * size + x
                if (invert && !isFunction[idx]) dark[idx] = !dark[idx]
            }
        }

        /** The standard's penalty score: long runs, 2x2 blocks, finder-like runs, dark balance. */
        fun penalty(): Int {
            var result = 0
            fun lineScore(get: (Int) -> Boolean) {
                var runColor = false
                var run = 0
                val hist = IntArray(7)
                fun finderCount(): Int {
                    val n = hist[1]
                    val core = n > 0 && hist[2] == n && hist[3] == n * 3 && hist[4] == n && hist[5] == n
                    return (if (core && hist[0] >= n * 4 && hist[6] >= n) 1 else 0) +
                        (if (core && hist[6] >= n * 4 && hist[0] >= n) 1 else 0)
                }
                fun push(len: Int) {
                    var l = len
                    if (hist[0] == 0) l += size
                    System.arraycopy(hist, 0, hist, 1, hist.size - 1)
                    hist[0] = l
                }
                for (i in 0 until size) {
                    if (get(i) == runColor) {
                        run++
                        if (run == 5) result += 3 else if (run > 5) result++
                    } else {
                        push(run)
                        if (!runColor) result += finderCount() * 40
                        runColor = get(i)
                        run = 1
                    }
                }
                // Terminate the line as if followed by light modules.
                if (runColor) {
                    push(run)
                    run = 0
                }
                run += size
                push(run)
                result += finderCount() * 40
            }
            for (y in 0 until size) lineScore { x -> get(x, y) }
            for (x in 0 until size) lineScore { y -> get(x, y) }
            for (y in 0 until size - 1) for (x in 0 until size - 1) {
                val c = get(x, y)
                if (c == get(x + 1, y) && c == get(x, y + 1) && c == get(x + 1, y + 1)) result += 3
            }
            val darkCount = dark.count { it }
            val total = size * size
            val k = (Math.abs(darkCount * 20 - total * 10) + total - 1) / total - 1
            result += k * 10
            return result
        }
    }
}
