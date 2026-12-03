import java.security.SecureRandom;
import java.util.*;
import javax.net.ssl.*;
import support.Checks;

public class Test {
    public static void main(String[] args) throws Exception {
        SSLContext ctx = SSLContext.getDefault();
        Checks.assertTrue(ctx != null, "default SSLContext");
        SSLEngine engine = ctx.createSSLEngine();
        Checks.assertTrue(engine.getSupportedProtocols().length > 0, "supported TLS protocols");
        Checks.assertTrue(engine.getSupportedCipherSuites().length > 0, "supported cipher suites");
        Checks.assertTrue(engine.getEnabledProtocols().length > 0, "enabled TLS protocols");

        SecureRandom sr = new SecureRandom();
        byte[] b1 = new byte[32];
        byte[] b2 = new byte[32];
        sr.nextBytes(b1);
        sr.nextBytes(b2);
        Checks.assertFalse(Arrays.equals(b1, b2), "SecureRandom non-constant");

        System.out.println("API.SECURITY.TLS_ENGINE_METADATA passed");
    }
}
