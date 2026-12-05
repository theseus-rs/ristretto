import java.net.InetAddress;
import java.net.InetSocketAddress;
import java.net.NetworkInterface;
import java.net.StandardProtocolFamily;
import java.net.StandardSocketOptions;
import java.nio.channels.DatagramChannel;
import java.nio.channels.MembershipKey;
import support.Checks;

public class Test {
    static void checkFamily(StandardProtocolFamily family, String groupName, String loopback) throws Exception {
        InetAddress source = InetAddress.getByName(loopback);
        NetworkInterface nic = NetworkInterface.getByInetAddress(source);
        if (nic == null && family == StandardProtocolFamily.INET6) return;
        Checks.assertTrue(nic != null, "loopback interface");
        InetAddress group = InetAddress.getByName(groupName);
        MembershipKey active;
        try (DatagramChannel ch = DatagramChannel.open(family)) {
            ch.bind(new InetSocketAddress(0));
            ch.setOption(StandardSocketOptions.IP_MULTICAST_IF, nic);
            Checks.assertTrue(nic.equals(ch.getOption(StandardSocketOptions.IP_MULTICAST_IF)), "outgoing interface");
            ch.setOption(StandardSocketOptions.IP_MULTICAST_TTL, 1);
            Checks.assertEquals(1, ch.getOption(StandardSocketOptions.IP_MULTICAST_TTL).intValue(), "hop limit");
            ch.setOption(StandardSocketOptions.IP_MULTICAST_LOOP, true);
            Checks.assertTrue(ch.getOption(StandardSocketOptions.IP_MULTICAST_LOOP), "loopback enabled");

            MembershipKey any = ch.join(group, nic);
            Checks.assertTrue(any == ch.join(group, nic), "duplicate join reuses the same key");
            Checks.assertTrue(any.isValid() && any.channel() == ch && any.networkInterface().equals(nic)
                    && any.group().equals(group) && any.sourceAddress() == null, "membership identity");
            Checks.assertThrows(IllegalStateException.class, () -> ch.join(group, nic, source), "mixed memberships");
            any.drop();
            any.drop();
            Checks.assertFalse(any.isValid(), "dropped membership");
            active = ch.join(group, nic);
            Checks.assertTrue(active != any && active.isValid(), "fresh key after drop");
        }
        Checks.assertFalse(active.isValid(), "closing the channel invalidates membership");
        try (DatagramChannel ch = DatagramChannel.open(family)) {
            ch.bind(new InetSocketAddress(0));
            MembershipKey any = ch.join(group, nic);
            try {
                Checks.assertTrue(any.block(source) == any, "block returns key");
                Checks.assertTrue(any.block(source) == any, "blocking twice is idempotent");
                any.unblock(source);
                Checks.assertThrows(IllegalStateException.class, () -> any.unblock(source), "not blocked");
            } catch (UnsupportedOperationException unsupported) {
                // Source filtering is optional for each protocol family.
            }
        }
        // Use a fresh socket for source filtering. Darwin may retain the source
        // filter on a socket after the source-specific membership is dropped.
        try (DatagramChannel ch = DatagramChannel.open(family)) {
            ch.bind(new InetSocketAddress(0));
            try {
                MembershipKey only = ch.join(group, nic, source);
                Checks.assertTrue(source.equals(only.sourceAddress()), "source-specific membership");
                Checks.assertTrue(only == ch.join(group, nic, source), "same source-specific key");
                Checks.assertThrows(IllegalStateException.class, () -> only.block(source), "source-specific block");
                only.drop();
            } catch (UnsupportedOperationException unsupported) {
                // A platform may support any-source memberships only.
            }
        }
    }

    public static void main(String[] args) throws Exception {
        checkFamily(StandardProtocolFamily.INET, "239.255.42.42", "127.0.0.1");
        checkFamily(StandardProtocolFamily.INET6, "ff12::42", "::1");
        System.out.println("multicast membership passed");
    }
}
