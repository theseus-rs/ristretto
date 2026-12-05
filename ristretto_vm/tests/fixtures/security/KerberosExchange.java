import java.net.InetAddress;
import java.nio.charset.StandardCharsets;
import java.util.Arrays;
import org.ietf.jgss.*;

public class KerberosExchange {
    public static void main(String[] args) throws Exception {
        GSSManager manager = GSSManager.getInstance();
        Oid krb5 = new Oid("1.2.840.113554.1.2.2");
        GSSName service = manager.createName("service/localhost@RISTRETTO.TEST", new Oid("1.2.840.113554.1.2.2.1"), krb5);
        GSSCredential client = manager.createCredential(null, GSSCredential.DEFAULT_LIFETIME,
                krb5, GSSCredential.INITIATE_ONLY);
        GSSCredential server = manager.createCredential(service, GSSCredential.DEFAULT_LIFETIME,
                krb5, GSSCredential.ACCEPT_ONLY);
        GSSContext initiator = manager.createContext(service, krb5, client, GSSContext.DEFAULT_LIFETIME);
        GSSContext acceptor = manager.createContext(server);
        try {
            check(client.getUsage(krb5) == GSSCredential.INITIATE_ONLY, "initiator usage");
            check(server.getUsage(krb5) == GSSCredential.ACCEPT_ONLY, "acceptor usage");
            check(client.getRemainingInitLifetime(krb5) > 0, "initial credentials");
            check(server.getRemainingAcceptLifetime(krb5) > 0, "acceptor credentials");
            initiator.requestMutualAuth(true);
            initiator.requestConf(true);
            initiator.requestInteg(true);
            InetAddress loopback = InetAddress.getByAddress(new byte[]{127, 0, 0, 1});
            ChannelBinding binding = new ChannelBinding(loopback, loopback, new byte[]{1, 2, 3});
            initiator.setChannelBinding(binding);
            acceptor.setChannelBinding(binding);
            byte[] request = initiator.initSecContext(new byte[0], 0, 0);
            byte[] reply = acceptor.acceptSecContext(request, 0, request.length);
            initiator.initSecContext(reply, 0, reply.length);
            check(initiator.isEstablished() && acceptor.isEstablished(), "mutual authentication");
            check(acceptor.getSrcName().equals(client.getName()), "client principal");
            check(initiator.getTargName().equals(server.getName()), "service principal");
            check(acceptor.getMech().equals(krb5) && initiator.getLifetime() > 0, "mechanism and lifetime");

            byte[] text = "protected message".getBytes(StandardCharsets.UTF_8);
            check(initiator.getWrapSizeLimit(0, true, 4096) >= text.length, "wrap size limit");
            for (boolean privacy : new boolean[]{false, true}) {
                MessageProp prop = new MessageProp(0, privacy);
                byte[] wrapped = initiator.wrap(text, 0, text.length, prop);
                prop = new MessageProp(0, false);
                check(Arrays.equals(text, acceptor.unwrap(wrapped, 0, wrapped.length, prop)), "unwrap");
                check(prop.getPrivacy() == privacy, "privacy");
            }
            byte[] mic = acceptor.getMIC(text, 0, text.length, new MessageProp(0, false));
            initiator.verifyMIC(mic, 0, mic.length, text, 0, text.length, new MessageProp(0, false));

            MessageProp replay = new MessageProp(0, false);
            initiator.verifyMIC(mic, 0, mic.length, text, 0, text.length, replay);
            check(replay.isDuplicateToken() || replay.isOldToken(), "repeated MIC");
            byte[] altered = text.clone();
            altered[0]++;
            try {
                initiator.verifyMIC(mic, 0, mic.length, altered, 0, altered.length, new MessageProp(0, false));
                throw new AssertionError("modified message accepted");
            } catch (GSSException expected) {
                check(expected.getMajor() == GSSException.BAD_MIC, "MIC failure status");
            }

            if (acceptor.isTransferable()) {
                byte[] exported = acceptor.export();
                acceptor = manager.createContext(exported);
                check(acceptor.getSrcName().equals(client.getName()), "transferred client principal");
                byte[] next = acceptor.wrap(text, 0, text.length, new MessageProp(0, true));
                check(Arrays.equals(text, initiator.unwrap(next, 0, next.length, new MessageProp(0, false))),
                        "transferred context sequence");
            }
        } finally {
            acceptor.dispose();
            initiator.dispose();
            client.dispose();
            server.dispose();
        }
        checkDefaultCredentials(manager, service, krb5);
        System.out.println("Kerberos exchange passed");
    }

    private static void checkDefaultCredentials(GSSManager manager, GSSName service, Oid krb5) throws Exception {
        GSSContext initiator = manager.createContext(service, krb5, null, GSSContext.DEFAULT_LIFETIME);
        GSSContext acceptor = manager.createContext((GSSCredential) null);
        try {
            initiator.requestMutualAuth(true);
            byte[] request = initiator.initSecContext(new byte[0], 0, 0);
            byte[] response = acceptor.acceptSecContext(request, 0, request.length);
            initiator.initSecContext(response, 0, response.length);
            check(initiator.isEstablished() && acceptor.isEstablished(), "default credential exchange");
            check(initiator.getSrcName().equals(acceptor.getSrcName()), "default initiator principal");
            check(initiator.getTargName().equals(acceptor.getTargName()), "default acceptor principal");
            check(acceptor.getTargName().equals(service), "default acceptor service");
            check(initiator.getSrcName().toString().equals("client@RISTRETTO.TEST"), "ticket cache principal");
        } finally {
            acceptor.dispose();
            initiator.dispose();
        }
    }

    private static void check(boolean condition, String message) {
        if (!condition) throw new AssertionError(message);
    }
}
