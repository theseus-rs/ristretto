import java.io.ByteArrayInputStream;
import java.io.ByteArrayOutputStream;
import java.nio.charset.StandardCharsets;
import java.util.Arrays;
import java.util.zip.Adler32;
import java.util.zip.CRC32;
import java.util.zip.Deflater;
import java.util.zip.GZIPInputStream;
import java.util.zip.GZIPOutputStream;
import java.util.zip.Inflater;

public class Test {
    private static byte[] roundTripDeflate(byte[] input, boolean nowrap, byte[] dict) throws Exception {
        Deflater def = new Deflater(Deflater.BEST_COMPRESSION, nowrap);
        if (dict != null) {
            def.setDictionary(dict);
        }
        def.setInput(input);
        def.finish();
        ByteArrayOutputStream comp = new ByteArrayOutputStream();
        byte[] buf = new byte[64];
        while (!def.finished()) {
            int n = def.deflate(buf);
            comp.write(buf, 0, n);
        }
        def.end();

        Inflater inf = new Inflater(nowrap);
        inf.setInput(comp.toByteArray());
        ByteArrayOutputStream out = new ByteArrayOutputStream();
        while (!inf.finished()) {
            int n = inf.inflate(buf);
            if (n == 0 && inf.needsDictionary()) {
                inf.setDictionary(dict);
            } else if (n > 0) {
                out.write(buf, 0, n);
            } else {
                break;
            }
        }
        inf.end();
        return out.toByteArray();
    }

    public static void main(String[] args) throws Exception {
        StringBuilder sb = new StringBuilder();
        for (int i = 0; i < 200; i++) {
            sb.append("conformance-compression-payload-").append(i).append(';');
        }
        byte[] data = sb.toString().getBytes(StandardCharsets.UTF_8);
        byte[] dict = "conformance-compression-payload-".getBytes(StandardCharsets.UTF_8);

        System.out.println("ZLIB_OK:" + Arrays.equals(data, roundTripDeflate(data, false, null)));
        System.out.println("RAW_OK:" + Arrays.equals(data, roundTripDeflate(data, true, null)));
        System.out.println("DICT_OK:" + Arrays.equals(data, roundTripDeflate(data, false, dict)));

        ByteArrayOutputStream gzOut = new ByteArrayOutputStream();
        try (GZIPOutputStream gos = new GZIPOutputStream(gzOut)) {
            gos.write(data);
        }
        ByteArrayOutputStream gzDec = new ByteArrayOutputStream();
        try (GZIPInputStream gis = new GZIPInputStream(new ByteArrayInputStream(gzOut.toByteArray()))) {
            byte[] buf = new byte[128];
            int r;
            while ((r = gis.read(buf)) != -1) {
                gzDec.write(buf, 0, r);
            }
        }
        System.out.println("GZIP_OK:" + Arrays.equals(data, gzDec.toByteArray()));

        CRC32 crc = new CRC32();
        crc.update(data);
        Adler32 adler = new Adler32();
        adler.update(data);
        System.out.println("CRC32:" + Long.toHexString(crc.getValue()) + "|ADLER32:" + Long.toHexString(adler.getValue()));
    }
}
