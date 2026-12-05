import java.net.Proxy;
import java.net.ProxySelector;
import java.net.Socket;
import java.net.SocketOption;
import java.net.URI;
import java.nio.channels.SocketChannel;
import java.util.List;
import java.util.Set;
import jdk.net.ExtendedSocketOptions;
import support.Checks;

public class Test {
    public static void main(String[] args) throws Exception {
        // 1. ExtendedSocketOptions TCP keepalive round-trip on Socket and SocketChannel
        try (Socket socket = new Socket()) {
            Set<SocketOption<?>> opts = socket.supportedOptions();
            Checks.assertTrue(opts != null && !opts.isEmpty(), "Socket supportedOptions non-empty");
            if (opts.contains(ExtendedSocketOptions.TCP_KEEPIDLE)) {
                socket.setOption(ExtendedSocketOptions.TCP_KEEPIDLE, 42);
                Checks.assertEquals(
                    socket.getOption(ExtendedSocketOptions.TCP_KEEPIDLE),
                    Integer.valueOf(42),
                    "Socket TCP_KEEPIDLE round-trip"
                );
            }
            if (opts.contains(ExtendedSocketOptions.TCP_KEEPINTERVAL)) {
                socket.setOption(ExtendedSocketOptions.TCP_KEEPINTERVAL, 7);
                Checks.assertEquals(
                    socket.getOption(ExtendedSocketOptions.TCP_KEEPINTERVAL),
                    Integer.valueOf(7),
                    "Socket TCP_KEEPINTERVAL round-trip"
                );
            }
            if (opts.contains(ExtendedSocketOptions.TCP_KEEPCOUNT)) {
                socket.setOption(ExtendedSocketOptions.TCP_KEEPCOUNT, 5);
                Checks.assertEquals(
                    socket.getOption(ExtendedSocketOptions.TCP_KEEPCOUNT),
                    Integer.valueOf(5),
                    "Socket TCP_KEEPCOUNT round-trip"
                );
            }
        }

        try (SocketChannel channel = SocketChannel.open()) {
            Set<SocketOption<?>> opts = channel.supportedOptions();
            if (opts.contains(ExtendedSocketOptions.TCP_KEEPIDLE)) {
                channel.setOption(ExtendedSocketOptions.TCP_KEEPIDLE, 30);
                Checks.assertEquals(
                    channel.getOption(ExtendedSocketOptions.TCP_KEEPIDLE),
                    Integer.valueOf(30),
                    "SocketChannel TCP_KEEPIDLE round-trip"
                );
            }
        }

        // 2. Default ProxySelector returns a valid non-empty list of Proxy objects
        ProxySelector selector = ProxySelector.getDefault();
        Checks.assertTrue(selector != null, "default ProxySelector non-null");
        List<Proxy> proxies = selector.select(URI.create("http://example.com"));
        Checks.assertTrue(proxies != null && !proxies.isEmpty(), "ProxySelector.select non-empty");
        for (Proxy p : proxies) {
            Checks.assertTrue(p != null && p.type() != null, "Proxy entry non-null");
        }

        System.out.println("API.NET.EXTENDED_SOCKET_OPTIONS_AND_PROXY passed");
    }
}
