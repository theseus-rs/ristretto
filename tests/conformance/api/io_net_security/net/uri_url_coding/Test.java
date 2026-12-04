import java.net.*;
import support.Checks;

public class Test {
    public static void main(String[] args) throws Exception {
        URI base = new URI("https://example.com:8443/a/b/c.html?x=1#frag");
        Checks.assertEquals(base.getScheme(), "https", "scheme");
        Checks.assertEquals(base.getHost(), "example.com", "host");
        Checks.assertEquals(base.getPort(), 8443, "port");
        Checks.assertEquals(base.getPath(), "/a/b/c.html", "path");
        Checks.assertEquals(base.getQuery(), "x=1", "query");
        Checks.assertEquals(base.getFragment(), "frag", "fragment");

        URI resolved = base.resolve("../d/e.txt");
        Checks.assertEquals(resolved.toString(), "https://example.com:8443/a/d/e.txt", "URI.resolve");
        Checks.assertEquals(new URI("https://example.com:8443/a/").relativize(resolved).toString(), "d/e.txt", "URI.relativize");
        Checks.assertEquals(new URI("/x/y/../z/./w").normalize().toString(), "/x/z/w", "URI.normalize");
        Checks.assertThrows(URISyntaxException.class, () -> new URI("http://[::1"), "invalid URI throws URISyntaxException");

        URL url = resolved.toURL();
        Checks.assertEquals(url.getProtocol(), "https", "URL protocol");
        Checks.assertEquals(url.getPath(), "/a/d/e.txt", "URL path");

        String enc = URLEncoder.encode("hello world & 100%!", "UTF-8");
        Checks.assertEquals(enc, "hello+world+%26+100%25%21", "URLEncoder");
        Checks.assertEquals(URLDecoder.decode(enc, "UTF-8"), "hello world & 100%!", "URLDecoder");

        Checks.assertEquals(IDN.toASCII("bücher.example"), "xn--bcher-kva.example", "IDN.toASCII");
        Checks.assertEquals(IDN.toUnicode("xn--bcher-kva.example"), "bücher.example", "IDN.toUnicode");

        System.out.println("API.NET.URI_URL_CODING passed");
    }
}
