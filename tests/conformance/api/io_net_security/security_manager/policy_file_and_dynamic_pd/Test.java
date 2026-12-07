import java.net.URL;
import java.security.AccessControlException;
import java.security.AccessController;
import java.security.Permission;
import java.security.Policy;
import java.security.ProtectionDomain;
import java.util.PropertyPermission;

public class Test {
    public interface DynamicProbe {
        String check(String prop);
    }

    public static class DynamicProbeImpl implements DynamicProbe {
        @Override
        @SuppressWarnings("removal")
        public String check(String prop) {
            try {
                AccessController.checkPermission(new PropertyPermission(prop, "read"));
                return "ALLOWED";
            } catch (AccessControlException e) {
                return "DENIED";
            }
        }
    }

    @SuppressWarnings("removal")
    public static void main(String[] args) throws Exception {
        // 1. Startup -Djava.security.policy==policy.txt governs classpath class Test dynamically
        ProtectionDomain pd = Test.class.getProtectionDomain();
        System.out.println("pd.nonNull=" + (pd != null));
        System.out.println("pd.classLoader.nonNull=" + (pd != null && pd.getClassLoader() != null));
        System.out.println("pd.codeSource.nonNull=" + (pd != null && pd.getCodeSource() != null));
        System.out.println("pd.sameForSibling=" + (pd == DynamicProbeImpl.class.getProtectionDomain()));

        // Granted in policy.txt
        try {
            AccessController.checkPermission(new PropertyPermission("policy.granted.prop", "read"));
            System.out.println("policy.granted=ALLOWED");
        } catch (AccessControlException e) {
            System.out.println("policy.granted=DENIED");
        }

        // Not granted in policy.txt
        try {
            AccessController.checkPermission(new PropertyPermission("policy.denied.prop", "read"));
            System.out.println("policy.denied=ALLOWED");
        } catch (AccessControlException e) {
            System.out.println("policy.denied=DENIED");
        }

        // 2. Dynamic Policy.setPolicy + Policy.refresh changes already-loaded ProtectionDomains
        Class<?> probeClass = DomainHelper.loadInDynamicDomain(
                DynamicProbeImpl.class, new URL("file:/synthetic/dynamic-probe/"));
        DynamicProbe probe = (DynamicProbe) probeClass.getConstructor().newInstance();

        System.out.println("before.setPolicy=" + probe.check("dynamic.toggle.prop"));

        final boolean[] toggle = new boolean[]{false};
        final Policy original = Policy.getPolicy();
        Policy.setPolicy(new Policy() {
            @Override
            public boolean implies(ProtectionDomain domain, Permission permission) {
                if (permission instanceof PropertyPermission
                        && "dynamic.toggle.prop".equals(permission.getName())) {
                    return toggle[0];
                }
                return original.implies(domain, permission);
            }

            @Override
            public void refresh() {
                toggle[0] = true;
            }
        });

        try {
            System.out.println("after.setPolicy.beforeRefresh=" + probe.check("dynamic.toggle.prop"));
            Policy.getPolicy().refresh();
            System.out.println("after.refresh=" + probe.check("dynamic.toggle.prop"));
            // Also verify Test's own classpath ProtectionDomain dynamically picks up the new Policy!
            try {
                AccessController.checkPermission(new PropertyPermission("dynamic.toggle.prop", "read"));
                System.out.println("classpath.afterRefresh=ALLOWED");
            } catch (AccessControlException e) {
                System.out.println("classpath.afterRefresh=DENIED");
            }
        } finally {
            Policy.setPolicy(original);
        }
    }
}
