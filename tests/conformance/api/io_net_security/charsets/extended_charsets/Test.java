import java.nio.charset.Charset;
import java.util.SortedMap;

public class Test {
    private static void check(String csName, String sample) {
        Charset cs = Charset.forName(csName);
        byte[] enc = sample.getBytes(cs);
        String dec = new String(enc, cs);
        System.out.println(cs.name() + "|OK:" + sample.equals(dec) + "|LEN:" + enc.length);
    }

    public static void main(String[] args) {
        check("UTF-8", "Hello-\u00E9-\u65E5\u672C-\uD83D\uDE80");
        check("UTF-16BE", "Hello-\u00E9-\u65E5\u672C-\uD83D\uDE80");
        check("UTF-16LE", "Hello-\u00E9-\u65E5\u672C-\uD83D\uDE80");
        check("ISO-8859-1", "Caf\u00E9-123");
        check("windows-1252", "Euro:\u20AC-Caf\u00E9");
        check("Shift_JIS", "\u65E5\u672C\u8A9E-123");
        check("EUC-JP", "\u65E5\u672C\u8A9E-123");
        check("GBK", "\u4E2D\u6587-123");

        SortedMap<String, Charset> avail = Charset.availableCharsets();
        System.out.println("HAS_EXT:" + (avail.containsKey("Shift_JIS") && avail.containsKey("GBK") && avail.size() > 50));
    }
}
