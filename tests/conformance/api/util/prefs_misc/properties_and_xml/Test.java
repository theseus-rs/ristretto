import java.io.ByteArrayInputStream;
import java.io.ByteArrayOutputStream;
import java.io.StringReader;
import java.util.Properties;

public class Test {
    public static void main(String[] args) throws Exception {
        String raw = "# comment\n"
                + "simple = value1\n"
                + "escaped\\:key = line1\\\n"
                + "   line2\n"
                + "unicode = caf\\u00E9\n";
        Properties p = new Properties();
        p.load(new StringReader(raw));
        System.out.println("SIMPLE:" + p.getProperty("simple"));
        System.out.println("ESCAPED:" + p.getProperty("escaped:key"));
        System.out.println("UNICODE:" + p.getProperty("unicode"));

        ByteArrayOutputStream xmlOut = new ByteArrayOutputStream();
        p.storeToXML(xmlOut, "conformance-xml", "UTF-8");
        Properties p2 = new Properties();
        p2.loadFromXML(new ByteArrayInputStream(xmlOut.toByteArray()));
        System.out.println("XML_EQ:" + p.equals(p2));

        Properties defaults = new Properties();
        defaults.setProperty("fallback", "from-default");
        defaults.setProperty("simple", "ignored");
        Properties layered = new Properties(defaults);
        layered.setProperty("simple", "override");
        System.out.println("LAYERED:" + layered.getProperty("simple") + "|" + layered.getProperty("fallback"));
    }
}
