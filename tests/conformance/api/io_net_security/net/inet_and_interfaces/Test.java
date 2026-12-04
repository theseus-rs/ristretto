import java.net.*;
import java.util.*;
import support.Checks;

public class Test {
    public static void main(String[] args) throws Exception {
        InetAddress loop = InetAddress.getLoopbackAddress();
        Checks.assertTrue(loop.isLoopbackAddress(), "loopback");

        InetAddress v4 = InetAddress.getByName("127.0.0.1");
        Checks.assertTrue(v4 instanceof Inet4Address, "Inet4Address");
        Checks.assertEquals(v4.getHostAddress(), "127.0.0.1", "v4 address");
        Checks.assertEquals(v4.getAddress().length, 4, "v4 4 bytes");

        InetAddress v6 = InetAddress.getByName("::1");
        Checks.assertTrue(v6 instanceof Inet6Address, "Inet6Address");
        Checks.assertTrue(v6.isLoopbackAddress(), "v6 loopback");
        Checks.assertEquals(v6.getAddress().length, 16, "v6 16 bytes");

        InetSocketAddress sa = new InetSocketAddress(v4, 8080);
        Checks.assertEquals(sa.getPort(), 8080, "port");
        Checks.assertFalse(sa.isUnresolved(), "resolved");
        InetSocketAddress unres = InetSocketAddress.createUnresolved("example.invalid", 9000);
        Checks.assertTrue(unres.isUnresolved(), "unresolved");

        Enumeration<NetworkInterface> nis = NetworkInterface.getNetworkInterfaces();
        Checks.assertTrue(nis != null && nis.hasMoreElements(), "at least one NetworkInterface");

        System.out.println("API.NET.INET_AND_INTERFACES passed");
    }
}
