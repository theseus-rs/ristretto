import java.security.KeyStore;
import java.security.cert.Certificate;
import java.util.Enumeration;

/** Compatibility coverage for macOS KeychainStore backed by Security.framework. */
public class Test {
    public static void main(String[] args) throws Exception {
        KeyStore userStore = KeyStore.getInstance("KeychainStore");
        userStore.load(null, null);
        System.out.println("user store type: " + userStore.getType());
        System.out.println("user store non-negative size: " + (userStore.size() >= 0));
        System.out.println("missing alias absent: "
                + !userStore.containsAlias("ristretto-nonexistent-keychain-alias"));
        System.out.println("missing cert null: "
                + (userStore.getCertificate("ristretto-nonexistent-keychain-alias") == null));
        System.out.println("missing key null: "
                + (userStore.getKey("ristretto-nonexistent-keychain-alias", null) == null));

        int javaVersion = Integer.parseInt(
                System.getProperty("java.specification.version").replace("1.", ""));
        if (javaVersion >= 25) {
            KeyStore rootStore = KeyStore.getInstance("KeychainStore-ROOT");
            rootStore.load(null, null);
            System.out.println("root store type: " + rootStore.getType());
            System.out.println("root store has entries: " + (rootStore.size() > 0));
            Enumeration<String> aliases = rootStore.aliases();
            boolean foundCert = false;
            if (aliases.hasMoreElements()) {
                String alias = aliases.nextElement();
                Certificate cert = rootStore.getCertificate(alias);
                foundCert = cert != null && "X.509".equals(cert.getType());
            }
            System.out.println("root store first cert is X.509: " + foundCert);
        }
    }
}
