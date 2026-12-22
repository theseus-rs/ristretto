import java.security.KeyStore;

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
            // Only verify provider lookup for KeychainStore-ROOT here; loading all ~160 macOS
            // system root X.509 certificates under llvm-cov exceeds the 120s compatibility timeout
            // and is covered with a bounded sample in `keychainstore.rs` unit tests.
            KeyStore rootStore = KeyStore.getInstance("KeychainStore-ROOT");
            System.out.println("root store type: " + rootStore.getType());
        }
    }
}
