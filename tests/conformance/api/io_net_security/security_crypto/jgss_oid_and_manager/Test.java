import java.net.InetAddress;
import java.nio.charset.StandardCharsets;
import java.util.Arrays;
import org.ietf.jgss.ChannelBinding;
import org.ietf.jgss.GSSException;
import org.ietf.jgss.GSSManager;
import org.ietf.jgss.GSSName;
import org.ietf.jgss.MessageProp;
import org.ietf.jgss.Oid;
import support.Checks;

public class Test {
    public static void main(String[] args) throws Exception {
        // Oid string <-> DER encoding round-trip
        Oid krb5 = new Oid("1.2.840.113554.1.2.2");
        Oid spnego = new Oid("1.3.6.1.5.5.2");
        byte[] krb5Der = krb5.getDER();
        Checks.assertEquals(0x06, krb5Der[0] & 0xFF, "ASN.1 OID tag");
        Checks.assertEquals(krb5, new Oid(krb5Der), "Oid DER round-trip");
        Checks.assertFalse(krb5.equals(spnego), "Distinct Oids not equal");
        Checks.assertTrue(krb5.containedIn(new Oid[]{spnego, krb5}), "Oid.containedIn");

        Checks.assertThrows(GSSException.class, new Checks.ThrowingRunnable() {
            public void run() throws Throwable {
                new Oid("not.an.oid");
            }
        }, "Invalid OID throws GSSException");

        // GSSManager default mechanism discovery & name lifecycle
        GSSManager mgr = GSSManager.getInstance();
        Oid[] mechs = mgr.getMechs();
        Checks.assertTrue(mechs != null && mechs.length > 0, "GSSManager exposes mechanisms");
        Checks.assertTrue(krb5.containedIn(mechs), "Kerberos 5 OID listed in GSSManager.getMechs()");

        Oid[] nameTypes = mgr.getNamesForMech(krb5);
        Checks.assertTrue(nameTypes != null && nameTypes.length > 0, "Kerberos 5 supports name types");

        GSSName user = mgr.createName("alice@EXAMPLE.COM", GSSName.NT_USER_NAME);
        Checks.assertEquals("alice@EXAMPLE.COM", user.toString(), "GSSName.toString");
        Checks.assertEquals(GSSName.NT_USER_NAME, user.getStringNameType(), "GSSName type");
        GSSName mn = user.canonicalize(krb5);
        Checks.assertTrue(mn.isMN(), "Canonicalized name is MN");
        byte[] exported = mn.export();
        Checks.assertTrue(exported != null && exported.length > 4, "Exported name non-empty");
        Checks.assertEquals(0x04, exported[0] & 0xFF, "RFC 2743 token ID byte 0");
        Checks.assertEquals(0x01, exported[1] & 0xFF, "RFC 2743 token ID byte 1");

        // ChannelBinding & MessageProp value contracts
        InetAddress loop = InetAddress.getByAddress(new byte[]{127, 0, 0, 1});
        byte[] appData = "tls-server-end-point:abc".getBytes(StandardCharsets.UTF_8);
        ChannelBinding cb1 = new ChannelBinding(loop, loop, appData);
        ChannelBinding cb2 = new ChannelBinding(loop, loop, appData.clone());
        Checks.assertEquals(cb1, cb2, "ChannelBinding equality");
        Checks.assertTrue(Arrays.equals(appData, cb1.getApplicationData()), "ChannelBinding appData");

        MessageProp prop = new MessageProp(0, true);
        Checks.assertTrue(prop.getPrivacy(), "MessageProp privacy");
        Checks.assertEquals(0, prop.getQOP(), "MessageProp QOP");
        prop.setSupplementaryStates(true, false, true, false, 42, "minor-msg");
        Checks.assertTrue(prop.isDuplicateToken(), "MessageProp duplicate");
        Checks.assertFalse(prop.isOldToken(), "MessageProp old");
        Checks.assertTrue(prop.isUnseqToken(), "MessageProp unseq");
        Checks.assertFalse(prop.isGapToken(), "MessageProp gap");
        Checks.assertEquals(42, prop.getMinorStatus(), "MessageProp minor status");
        Checks.assertEquals("minor-msg", prop.getMinorString(), "MessageProp minor string");

        System.out.println("API.SECURITY.JGSS_OID_AND_MANAGER passed");
    }
}
