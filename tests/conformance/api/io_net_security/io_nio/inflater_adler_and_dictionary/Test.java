import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.FileOutputStream;
import java.io.InputStream;
import java.nio.charset.StandardCharsets;
import java.util.Arrays;
import java.util.zip.Adler32;
import java.util.zip.Deflater;
import java.util.zip.Inflater;
import java.util.zip.ZipEntry;
import java.util.zip.ZipFile;
import java.util.zip.ZipOutputStream;

public class Test {
    private static int adler32(byte[] data) {
        Adler32 checksum = new Adler32();
        checksum.update(data);
        return (int) checksum.getValue();
    }

    private static byte[] compress(byte[] input, byte[] dict) {
        Deflater deflater = new Deflater();
        try {
            if (dict != null) {
                deflater.setDictionary(dict);
            }
            deflater.setInput(input);
            deflater.finish();
            ByteArrayOutputStream out = new ByteArrayOutputStream();
            byte[] buf = new byte[256];
            while (!deflater.finished()) {
                int n = deflater.deflate(buf);
                out.write(buf, 0, n);
            }
            return out.toByteArray();
        } finally {
            deflater.end();
        }
    }

    private static void checkDeflaterChecksum(byte[] payload) {
        byte[] dictionary = {2, 3, 7, 98};
        int dictionaryChecksum = adler32(Arrays.copyOf(dictionary, 3));
        for (boolean raw : new boolean[]{false, true}) {
            Deflater deflater = new Deflater(Deflater.BEST_SPEED, raw);
            try {
                deflater.setDictionary(dictionary, 0, 3);
                int beforeHeader = raw ? 1 : dictionaryChecksum;
                if (deflater.getAdler() != beforeHeader) throw new AssertionError("dictionary checksum");
                if (deflater.deflate(new byte[0]) != 0 || deflater.getAdler() != beforeHeader)
                    throw new AssertionError("zero-length output changed the checksum");
                deflater.deflate(new byte[1]);
                if (deflater.getAdler() != 1) throw new AssertionError("checksum after header");
                deflater.setInput(payload);
                deflater.finish();
                byte[] output = new byte[7];
                while (!deflater.finished()) {
                    int n = deflater.deflate(output);
                    if (n == 0 && !deflater.finished()) throw new AssertionError("compressor stalled");
                    int consumed = (int) deflater.getBytesRead();
                    int expected = raw ? 1 : adler32(Arrays.copyOf(payload, consumed));
                    if (deflater.getAdler() != expected) throw new AssertionError("input checksum at " + consumed);
                }
                deflater.reset();
                if (deflater.getAdler() != 1 || deflater.getBytesWritten() != 0 || deflater.getBytesRead() != 0)
                    throw new AssertionError("checksum and counters after reset");
                deflater.setInput(payload);
                deflater.deflate(new byte[256], 0, 256, Deflater.SYNC_FLUSH);
                if (raw) {
                    deflater.setDictionary(dictionary);
                    if (deflater.getAdler() != 1) throw new AssertionError("raw dictionary after flush");
                } else {
                    try {
                        deflater.setDictionary(dictionary);
                        throw new AssertionError("zlib accepted a dictionary after its header");
                    } catch (IllegalArgumentException expected) {
                        if (deflater.getAdler() != adler32(payload)) throw new AssertionError("failed dictionary changed checksum");
                    }
                }
            } finally {
                deflater.end();
            }
        }
    }

    private static void checkStreamingLevelChange(byte[] payload) throws Exception {
        // The first half must be independently readable as soon as FULL_FLUSH returns.
        Deflater deflater = new Deflater(Deflater.NO_COMPRESSION);
        Inflater inflater = new Inflater();
        try {
            int split = payload.length / 2;
            byte[] block = new byte[128];
            deflater.setInput(payload, 0, split);
            int first = deflater.deflate(block, 0, block.length, Deflater.FULL_FLUSH);
            if (!deflater.needsInput() || deflater.getBytesRead() != split)
                throw new AssertionError("first input block");
            inflater.setInput(block, 0, first);
            byte[] restored = new byte[payload.length + 2];
            Arrays.fill(restored, (byte)-1);
            int length = inflater.inflate(restored, 1, payload.length);
            if (length != split || inflater.finished() || !inflater.needsInput())
                throw new AssertionError("first flushed block");

            deflater.setLevel(Deflater.BEST_COMPRESSION);
            deflater.setInput(payload, split, payload.length - split);
            deflater.finish();
            int total = first;
            for (int i = 0; !deflater.finished() && i < 128; i++) {
                Arrays.fill(block, (byte)-1);
                int count = deflater.deflate(block, 1, 7);
                if (block[0] != -1 || block[8] != -1) throw new AssertionError("deflate output bounds");
                total += count;
                inflater.setInput(block, 1, count);
                length += inflater.inflate(restored, 1 + length, restored.length - 1 - length);
                if (inflater.getRemaining() != 0) throw new AssertionError("unconsumed compressed data");
            }
            if (!deflater.finished() || !inflater.finished() || length != payload.length ||
                deflater.getBytesWritten() != total || inflater.getBytesRead() != total ||
                deflater.getBytesRead() != payload.length || inflater.getBytesWritten() != payload.length ||
                restored[0] != -1 || restored[restored.length - 1] != -1 ||
                !Arrays.equals(payload, Arrays.copyOfRange(restored, 1, length + 1))) {
                throw new AssertionError("level switch lost stream data or accounting");
            }
        } finally {
            deflater.end();
            inflater.end();
        }
    }

    public static void main(String[] args) throws Exception {
        byte[] payload = "Hello, Adler-32 inflater checksum test payload!".getBytes(StandardCharsets.UTF_8);
        checkDeflaterChecksum(payload);
        checkStreamingLevelChange(payload);
        int expectedPayloadAdler = adler32(payload);

        // 1. Standard zlib stream: initial adler == 1, matches payload after inflate, resets to 1.
        Inflater inflater = new Inflater();
        try {
            System.out.println("initial.adler=" + inflater.getAdler());
            byte[] compressed = compress(payload, null);
            inflater.setInput(compressed);
            byte[] out = new byte[payload.length + 16];
            int n = inflater.inflate(out);
            System.out.println("plain.match=" + Arrays.equals(payload, Arrays.copyOf(out, n)));
            System.out.println("plain.adlerMatch=" + (inflater.getAdler() == expectedPayloadAdler));

            inflater.reset();
            System.out.println("reset.adler=" + inflater.getAdler());
            System.out.println("reset.needsDict=" + inflater.needsDictionary());

            // 2. Preset dictionary zlib stream: needsDictionary, dict Adler-32, wrong dict rejected,
            //    correct dict completes inflation and updates Adler-32 to payload.
            byte[] dict = "shared-preset-dictionary-words".getBytes(StandardCharsets.UTF_8);
            byte[] dictPayload = "shared-preset-dictionary-words plus trailing payload".getBytes(StandardCharsets.UTF_8);
            byte[] dictCompressed = compress(dictPayload, dict);

            inflater.setInput(dictCompressed);
            byte[] dictOut = new byte[dictPayload.length + 16];
            int firstRead = inflater.inflate(dictOut);
            System.out.println("dict.firstRead=" + firstRead);
            System.out.println("dict.needsDict=" + inflater.needsDictionary());
            System.out.println("dict.adlerMatch=" + (inflater.getAdler() == adler32(dict)));

            boolean wrongDictRejected = false;
            try {
                inflater.setDictionary("wrong-dictionary".getBytes(StandardCharsets.UTF_8));
            } catch (IllegalArgumentException e) {
                wrongDictRejected = true;
            }
            System.out.println("dict.wrongRejected=" + wrongDictRejected);

            inflater.setDictionary(dict);
            int secondRead = inflater.inflate(dictOut);
            System.out.println("dict.match=" + Arrays.equals(dictPayload, Arrays.copyOf(dictOut, secondRead)));
            System.out.println("dict.payloadAdlerMatch=" + (inflater.getAdler() == adler32(dictPayload)));
        } finally {
            inflater.end();
        }

        // 3. ZipFile creation and reading across JDK 8-25.
        File tmp = File.createTempFile("ristretto-zip-conformance-", ".zip");
        try {
            try (ZipOutputStream zos = new ZipOutputStream(new FileOutputStream(tmp))) {
                zos.setComment("zip-archive-comment");
                ZipEntry entry = new ZipEntry("hello.txt");
                zos.putNextEntry(entry);
                zos.write(payload);
                zos.closeEntry();
            }
            try (ZipFile zf = new ZipFile(tmp)) {
                System.out.println("zip.size=" + zf.size());
                System.out.println("zip.comment=" + zf.getComment());
                ZipEntry entry = zf.getEntry("hello.txt");
                ByteArrayOutputStream readOut = new ByteArrayOutputStream();
                try (InputStream in = zf.getInputStream(entry)) {
                    byte[] buf = new byte[128];
                    int r;
                    while ((r = in.read(buf)) != -1) {
                        readOut.write(buf, 0, r);
                    }
                }
                System.out.println("zip.entryMatch=" + Arrays.equals(payload, readOut.toByteArray()));
            }
        } finally {
            tmp.delete();
        }
    }
}
