import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.util.Arrays;
import java.util.zip.CRC32;
import java.util.zip.Deflater;
import java.util.zip.Inflater;

public class Test {
    private static byte[] deflateWithBuffers(byte[] input, boolean directIn, boolean directOut, boolean nowrap, boolean changeLevel) {
        Deflater deflater = new Deflater(Deflater.DEFAULT_COMPRESSION, nowrap);
        try {
            ByteBuffer inBuf = directIn ? ByteBuffer.allocateDirect(input.length + 8) : ByteBuffer.allocate(input.length + 8);
            inBuf.position(4);
            inBuf.put(input);
            inBuf.flip();
            inBuf.position(4);

            deflater.setInput(inBuf);
            if (changeLevel) {
                deflater.setLevel(Deflater.BEST_SPEED);
            }
            deflater.finish();

            ByteBuffer outBuf = directOut ? ByteBuffer.allocateDirect(input.length + 128) : ByteBuffer.allocate(input.length + 128);
            outBuf.position(3);
            int total = 0;
            int guard = 0;
            while (!deflater.finished()) {
                if (++guard > 1000) {
                    throw new AssertionError("Deflater did not finish");
                }
                int n = deflater.deflate(outBuf);
                total += n;
                if (n == 0 && !deflater.finished() && !outBuf.hasRemaining()) {
                    throw new AssertionError("Output buffer exhausted");
                }
            }
            if (inBuf.hasRemaining()) {
                throw new AssertionError("Input not fully consumed: remaining=" + inBuf.remaining());
            }
            byte[] compressed = new byte[total];
            outBuf.position(3);
            outBuf.get(compressed);
            return compressed;
        } finally {
            deflater.end();
        }
    }

    private static byte[] inflateWithBuffers(byte[] compressed, int expectedLen, boolean directIn, boolean directOut, boolean nowrap) throws Exception {
        Inflater inflater = new Inflater(nowrap);
        try {
            ByteBuffer inBuf = directIn ? ByteBuffer.allocateDirect(compressed.length + 8) : ByteBuffer.allocate(compressed.length + 8);
            inBuf.position(2);
            inBuf.put(compressed);
            inBuf.flip();
            inBuf.position(2);
            inflater.setInput(inBuf);

            ByteBuffer outBuf = directOut ? ByteBuffer.allocateDirect(expectedLen + 64) : ByteBuffer.allocate(expectedLen + 64);
            outBuf.position(5);
            int total = 0;
            int guard = 0;
            while (!inflater.finished()) {
                if (++guard > 1000) {
                    throw new AssertionError("Inflater did not finish");
                }
                int n = inflater.inflate(outBuf);
                total += n;
                if (n == 0 && !inflater.finished()) {
                    throw new AssertionError("Inflater made no progress");
                }
            }
            byte[] result = new byte[total];
            outBuf.position(5);
            outBuf.get(result);
            return result;
        } finally {
            inflater.end();
        }
    }

    public static void main(String[] args) throws Exception {
        StringBuilder sb = new StringBuilder();
        for (int i = 0; i < 64; i++) {
            sb.append("Direct ByteBuffer compression payload line ").append(i).append('\n');
        }
        byte[] original = sb.toString().getBytes(StandardCharsets.UTF_8);

        boolean[] flags = {false, true};
        for (boolean dIn : flags) {
            for (boolean dOut : flags) {
                for (boolean nowrap : flags) {
                    byte[] compressed = deflateWithBuffers(original, dIn, dOut, nowrap, dIn && dOut);
                    byte[] restored = inflateWithBuffers(compressed, original.length, dOut, dIn, nowrap);
                    if (!Arrays.equals(original, restored)) {
                        throw new AssertionError("Mismatch for dIn=" + dIn + " dOut=" + dOut + " nowrap=" + nowrap);
                    }
                }
            }
        }
        System.out.println("all_combinations=ok");

        // Verify SYNC_FLUSH with direct buffers (as used by HTTP streaming GZIP handlers).
        Deflater syncDef = new Deflater(Deflater.DEFAULT_COMPRESSION, true);
        Inflater syncInf = new Inflater(true);
        try {
            byte[] chunk = "streaming-gzip-chunk-payload".getBytes(StandardCharsets.UTF_8);
            ByteBuffer in = ByteBuffer.allocateDirect(chunk.length);
            in.put(chunk).flip();
            CRC32 crc = new CRC32();
            crc.update(in.duplicate());

            syncDef.setInput(in);
            ByteBuffer comp = ByteBuffer.allocateDirect(512);
            int n1 = syncDef.deflate(comp, Deflater.SYNC_FLUSH);
            syncDef.finish();
            int n2 = syncDef.deflate(comp, Deflater.FULL_FLUSH);
            comp.flip();

            syncInf.setInput(comp);
            ByteBuffer out = ByteBuffer.allocateDirect(512);
            int decoded = 0;
            int guard = 0;
            while (!syncInf.finished() && ++guard < 100) {
                decoded += syncInf.inflate(out);
            }
            out.flip();
            byte[] actual = new byte[decoded];
            out.get(actual);
            CRC32 crc2 = new CRC32();
            crc2.update(actual);
            System.out.println("sync_flush=" + (n1 > 0) + "," + (n2 >= 0) + ","
                    + Arrays.equals(chunk, actual) + "," + (crc.getValue() == crc2.getValue()));
        } finally {
            syncDef.end();
            syncInf.end();
        }
    }
}
