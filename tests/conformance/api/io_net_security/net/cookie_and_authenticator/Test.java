import java.net.Authenticator;
import java.net.CookieManager;
import java.net.CookiePolicy;
import java.net.HttpCookie;
import java.net.InetAddress;
import java.net.PasswordAuthentication;
import java.net.URI;
import java.util.Arrays;
import java.util.Collections;
import java.util.HashMap;
import java.util.List;
import java.util.Map;

public class Test {
    public static void main(String[] args) throws Exception {
        CookieManager cm = new CookieManager(null, CookiePolicy.ACCEPT_ALL);
        URI uri = new URI("https://example.test/app/page");
        Map<String, List<String>> respHeaders = new HashMap<String, List<String>>();
        respHeaders.put("Set-Cookie", Arrays.asList("sid=abc123; Path=/app; HttpOnly", "theme=dark; Path=/"));
        cm.put(uri, respHeaders);

        List<HttpCookie> stored = cm.getCookieStore().get(uri);
        System.out.println("COOKIE_COUNT:" + stored.size());
        Map<String, List<String>> reqHeaders = cm.get(new URI("https://example.test/app/sub"), Collections.<String, List<String>>emptyMap());
        List<String> cookieVals = reqHeaders.get("Cookie");
        String joined = cookieVals == null ? "" : cookieVals.toString();
        System.out.println("HAS_SID:" + joined.contains("sid=abc123") + "|HAS_THEME:" + joined.contains("theme=dark"));

        // HttpCookie parsing and domain matching
        List<HttpCookie> parsed = HttpCookie.parse("Set-Cookie: tok=xyz; Domain=.example.test; Max-Age=60; Secure");
        HttpCookie c = parsed.get(0);
        System.out.println("PARSED:" + c.getName() + "=" + c.getValue() + "|SECURE:" + c.getSecure()
                + "|MATCH:" + HttpCookie.domainMatches(".example.test", "api.example.test"));

        // Authenticator invocation
        Authenticator.setDefault(new Authenticator() {
            @Override
            protected PasswordAuthentication getPasswordAuthentication() {
                return new PasswordAuthentication("alice", "secret".toCharArray());
            }
        });
        try {
            PasswordAuthentication pa = Authenticator.requestPasswordAuthentication(
                    "example.test", InetAddress.getLoopbackAddress(), 443, "https", "realm1", "Basic");
            System.out.println("AUTH:" + pa.getUserName() + "|" + new String(pa.getPassword()));
        } finally {
            Authenticator.setDefault(null);
        }
    }
}
