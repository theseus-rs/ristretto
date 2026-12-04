import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.util.zip.Adler32;
import java.util.zip.CRC32;

public class Test {
    public static void main(String[] args) {
        byte[] payload = "0123456789abcdef-direct-buffer-checksum-test-payload".getBytes(StandardCharsets.UTF_8);

        CRC32 crcArr = new CRC32();
        crcArr.update(payload, 5, payload.length - 9);

        ByteBuffer direct = ByteBuffer.allocateDirect(payload.length);
        direct.put(payload);
        direct.position(5);
        direct.limit(payload.length - 4);
        CRC32 crcDirect = new CRC32();
        crcDirect.update(direct);
        System.out.println("crc_match=" + (crcArr.getValue() == crcDirect.getValue())
                + " consumed=" + (direct.position() == direct.limit())
                + " nonzero=" + (crcDirect.getValue() != 0));

        Adler32 adlerArr = new Adler32();
        adlerArr.update(payload, 5, payload.length - 9);

        direct.position(5);
        direct.limit(payload.length - 4);
        Adler32 adlerDirect = new Adler32();
        adlerDirect.update(direct);
        System.out.println("adler_match=" + (adlerArr.getValue() == adlerDirect.getValue())
                + " consumed=" + (direct.position() == direct.limit())
                + " nonzero=" + (adlerDirect.getValue() != 1));
    }
}
