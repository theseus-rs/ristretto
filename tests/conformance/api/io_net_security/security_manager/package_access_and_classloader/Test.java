import java.io.ByteArrayOutputStream;
import java.io.InputStream;
import java.security.AccessControlException;
import java.security.CodeSource;
import java.security.Permission;
import java.security.Permissions;
import java.security.Policy;
import java.security.ProtectionDomain;
import java.security.Security;
import java.security.cert.Certificate;

public class Test {
    public static class DirectClasspathProbe {
        public static String callAlreadyLoaded() {
            return restricted.secret.SecretBox.ping();
        }

        public static String callFreshRestricted() {
            return restricted.secret.FreshSecretBox.ping();
        }
    }
    public interface UntrustedLoaderChecks {
        String tryCreateClassLoader();
        String tryGetClassLoader(Class<?> target);
        String tryGetProtectionDomain(Class<?> target);
        String tryForNameRestricted();
        String tryLoadClassRestricted();
        String tryDirectBytecodeReference();
    }

    public static class UntrustedLoaderChecksImpl implements UntrustedLoaderChecks {
        @Override
        public String tryCreateClassLoader() {
            try {
                new ClassLoader() {};
                return "ALLOWED";
            } catch (AccessControlException e) {
                return "DENIED";
            }
        }

        @Override
        public String tryGetClassLoader(Class<?> target) {
            try {
                target.getClassLoader();
                return "ALLOWED";
            } catch (AccessControlException e) {
                return "DENIED";
            }
        }

        @Override
        public String tryGetProtectionDomain(Class<?> target) {
            try {
                target.getProtectionDomain();
                return "ALLOWED";
            } catch (AccessControlException e) {
                return "DENIED";
            }
        }

        @Override
        public String tryForNameRestricted() {
            try {
                Class.forName("restricted.secret.SecretBox");
                return "ALLOWED";
            } catch (AccessControlException e) {
                return "DENIED";
            } catch (Exception e) {
                return "ERR:" + e.getClass().getSimpleName();
            }
        }

        @Override
        public String tryLoadClassRestricted() {
            try {
                Test.class.getClassLoader().loadClass("restricted.secret.SecretBox");
                return "ALLOWED";
            } catch (AccessControlException e) {
                return "DENIED";
            } catch (Exception e) {
                return "ERR:" + e.getClass().getSimpleName();
            }
        }

        @Override
        public String tryDirectBytecodeReference() {
            try {
                return "ALLOWED:" + restricted.secret.SecretBox.ping();
            } catch (AccessControlException e) {
                return "DENIED";
            }
        }
    }

    static final class ExposedDefiner extends ClassLoader {
        ExposedDefiner(ClassLoader parent) {
            super(parent);
        }

        Class<?> define(String name, byte[] bytes, ProtectionDomain pd) {
            return defineClass(name, bytes, 0, bytes.length, pd);
        }
    }

    public static void main(String[] args) throws Exception {
        // Add restricted.secret. to package.access security property
        String prev = Security.getProperty("package.access");
        String updated = (prev == null || prev.isEmpty())
                ? "restricted.secret."
                : prev + ",restricted.secret.";
        Security.setProperty("package.access", updated);

        // Pre-verify trusted code with AllPermission can still access SecretBox
        Class<?>[] untrustedClasses = DomainHelper.loadGroupInStaticDomain(
                new Class<?>[]{
                    UntrustedLoaderChecksImpl.class,
                    Class.forName(UntrustedLoaderChecksImpl.class.getName() + "$1"),
                },
                "file:/synthetic/untrusted-pkg/",
                new RuntimePermission("getClassLoader"));
        UntrustedLoaderChecks untrustedWithGetCl =
                (UntrustedLoaderChecks) untrustedClasses[0].getDeclaredConstructor().newInstance();

        Class<?>[] fullyUntrustedClasses = DomainHelper.loadGroupInStaticDomain(
                new Class<?>[]{
                    UntrustedLoaderChecksImpl.class,
                    Class.forName(UntrustedLoaderChecksImpl.class.getName() + "$1"),
                },
                "file:/synthetic/untrusted-none/");
        UntrustedLoaderChecks untrustedNone =
                (UntrustedLoaderChecks) fullyUntrustedClasses[0].getDeclaredConstructor().newInstance();

        System.out.println("createClassLoader=" + untrustedNone.tryCreateClassLoader());
        System.out.println("getClassLoader=" + untrustedNone.tryGetClassLoader(Test.class));
        System.out.println("getProtectionDomain=" + untrustedNone.tryGetProtectionDomain(Test.class));
        System.out.println("forName.restricted=" + untrustedWithGetCl.tryForNameRestricted());
        System.out.println("loadClass.restricted=" + untrustedWithGetCl.tryLoadClassRestricted());
        System.out.println("directRef.restricted=" + untrustedNone.tryDirectBytecodeReference());

        // Attempt to defineClass a class extending restricted.secret.SecretBox with an untrusted PD
        ByteArrayOutputStream subOut = new ByteArrayOutputStream();
        try (InputStream in = Test.class.getClassLoader().getResourceAsStream("UntrustedSub.class")) {
            byte[] buf = new byte[4096];
            int n;
            while ((n = in.read(buf)) != -1) {
                subOut.write(buf, 0, n);
            }
        }
        byte[] subBytes = subOut.toByteArray();
        ProtectionDomain emptyPd = new ProtectionDomain(
                new CodeSource(null, (Certificate[]) null), new Permissions());
        ExposedDefiner definer = new ExposedDefiner(Test.class.getClassLoader());
        try {
            definer.define("UntrustedSub", subBytes, emptyPd);
            System.out.println("defineSub.restricted=UNEXPECTED_OK");
        } catch (AccessControlException e) {
            System.out.println("defineSub.restricted=DENIED");
        }

        // Test VM constant-pool bytecode resolution from an AppClassLoader class when policy
        // denies RuntimePermission("accessClassInPackage.restricted.secret").
        final Policy originalPolicy = Policy.getPolicy();
        Policy.setPolicy(new Policy() {
            @Override
            public boolean implies(ProtectionDomain domain, Permission permission) {
                if (permission instanceof RuntimePermission
                        && "accessClassInPackage.restricted.secret".equals(permission.getName())) {
                    return false;
                }
                return originalPolicy.implies(domain, permission);
            }
        });
        try {
            System.out.println("appCl.vmDirectRef.alreadyLoaded=" + DirectClasspathProbe.callAlreadyLoaded());
            try {
                DirectClasspathProbe.callFreshRestricted();
                System.out.println("appCl.vmDirectRef.fresh=UNEXPECTED_OK");
            } catch (AccessControlException e) {
                System.out.println("appCl.vmDirectRef.fresh=DENIED");
            }
        } finally {
            Policy.setPolicy(originalPolicy);
        }

        // Trusted caller with AllPermission succeeds
        System.out.println("trusted.directRef=" + restricted.secret.SecretBox.ping());
    }
}
