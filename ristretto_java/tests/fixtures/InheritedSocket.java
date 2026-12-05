import java.net.InetSocketAddress;
import java.net.SocketAddress;
import java.net.UnixDomainSocketAddress;
import java.nio.channels.Channel;
import java.nio.channels.DatagramChannel;
import java.nio.channels.ServerSocketChannel;
import java.nio.channels.SocketChannel;
import java.nio.file.Files;
import java.nio.file.Path;

public class InheritedSocket {
    private static String address(SocketAddress address) {
        if (address instanceof UnixDomainSocketAddress unix) {
            return unix.getPath().toString();
        }
        InetSocketAddress inet = (InetSocketAddress) address;
        return inet.getAddress().getHostAddress() + ":" + inet.getPort();
    }

    public static void main(String[] args) throws Exception {
        Channel channel = System.inheritedChannel();
        if (channel != System.inheritedChannel()) {
            throw new AssertionError("inherited channel identity changed");
        }
        String description;
        if (channel instanceof SocketChannel client) {
            description = "connected " + address(client.getRemoteAddress());
        } else if (channel instanceof ServerSocketChannel server) {
            description = "listening " + address(server.getLocalAddress());
        } else if (channel instanceof DatagramChannel datagram) {
            description = "datagram " + address(datagram.getLocalAddress());
        } else if (channel == null) {
            description = "none";
        } else {
            throw new AssertionError("unexpected inherited channel " + channel);
        }
        if (channel != null) {
            channel.close();
            if (channel.isOpen()) {
                throw new AssertionError("inherited channel stayed open");
            }
        }
        // Closing the inherited channel also redirects the standard streams.
        Files.writeString(Path.of(args[0]), description);
    }
}
