import java.util.Arrays;
import org.ietf.jgss.GSSException;
import org.ietf.jgss.GSSManager;
import org.ietf.jgss.GSSName;
import org.ietf.jgss.Oid;
import support.Checks;

public class Test {
    public static void main(String[] args) throws Exception {
        GSSManager manager = GSSManager.getInstance();
        Oid kerberos = new Oid("1.2.840.113554.1.2.2");
        Oid principal = new Oid("1.2.840.113554.1.2.2.1");
        GSSName alice = manager.createName("alice@EXAMPLE.INVALID", principal, kerberos);
        GSSName other = manager.createName("alice/admin@EXAMPLE.INVALID", principal, kerberos);
        GSSName canonical = alice.canonicalize(kerberos);
        byte[] token = canonical.export();
        GSSName imported = manager.createName(token, GSSName.NT_EXPORT_NAME, kerberos);
        Checks.assertTrue(imported.isMN(), "imported name belongs to a mechanism");
        Checks.assertTrue(imported.equals(canonical), "canonical name survived export");
        Checks.assertFalse(imported.equals(other), "principal components remain distinct");
        Checks.assertTrue(Arrays.equals(token, imported.export()), "export round-trip");
        byte[] invalid = token.clone();
        invalid[0] = 0;
        Checks.assertThrows(GSSException.class,
                () -> manager.createName(invalid, GSSName.NT_EXPORT_NAME, kerberos),
                "invalid exported-name token ID");
        System.out.println("exported GSS names passed");
    }
}
