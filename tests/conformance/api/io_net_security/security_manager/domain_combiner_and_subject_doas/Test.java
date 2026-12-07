import java.net.URL;
import java.security.AccessControlContext;
import java.security.AccessControlException;
import java.security.AccessController;
import java.security.CodeSource;
import java.security.DomainCombiner;
import java.security.Permission;
import java.security.Permissions;
import java.security.Policy;
import java.security.Principal;
import java.security.PrivilegedAction;
import java.security.ProtectionDomain;
import java.security.cert.Certificate;
import java.util.Collections;
import java.util.PropertyPermission;
import javax.security.auth.Subject;

public class Test {
    public static final class NamedPrincipal implements Principal {
        private final String name;

        public NamedPrincipal(String name) {
            this.name = name;
        }

        @Override
        public String getName() {
            return name;
        }

        @Override
        public boolean equals(Object o) {
            return (o instanceof NamedPrincipal) && name.equals(((NamedPrincipal) o).name);
        }

        @Override
        public int hashCode() {
            return name.hashCode();
        }
    }

    public interface SubjectWorker {
        String checkProp(String propName);
        String readSubjectPrincipal();
    }

    @SuppressWarnings("removal")
    public static class SubjectWorkerImpl implements SubjectWorker {
        @Override
        public String checkProp(String propName) {
            try {
                AccessController.checkPermission(new PropertyPermission(propName, "read"));
                return "ALLOWED";
            } catch (AccessControlException e) {
                return "DENIED";
            }
        }

        @Override
        public String readSubjectPrincipal() {
            Subject s = Subject.getSubject(AccessController.getContext());
            if (s == null || s.getPrincipals().isEmpty()) {
                return "NONE";
            }
            return s.getPrincipals().iterator().next().getName();
        }
    }

    @SuppressWarnings("removal")
    public static void main(String[] args) throws Exception {
        // 1. Custom DomainCombiner + doPrivilegedWithCombiner vs plain doPrivileged
        final int[] combineCalls = new int[]{0};
        final DomainCombiner customCombiner = new DomainCombiner() {
            @Override
            public ProtectionDomain[] combine(ProtectionDomain[] current, ProtectionDomain[] assigned) {
                combineCalls[0]++;
                return current;
            }
        };
        AccessControlContext combinedAcc = new AccessControlContext(AccessController.getContext(), customCombiner);

        String combinerInside = AccessController.doPrivileged(new PrivilegedAction<String>() {
            @Override
            public String run() {
                boolean hasCombiner = AccessController.getContext().getDomainCombiner() == customCombiner;
                boolean preserved = AccessController.doPrivilegedWithCombiner(new PrivilegedAction<Boolean>() {
                    @Override
                    public Boolean run() {
                        return AccessController.getContext().getDomainCombiner() == customCombiner;
                    }
                });
                boolean dropped = AccessController.doPrivileged(new PrivilegedAction<Boolean>() {
                    @Override
                    public Boolean run() {
                        return AccessController.getContext().getDomainCombiner() == null;
                    }
                });
                return "has=" + hasCombiner + ",preserved=" + preserved + ",dropped=" + dropped;
            }
        }, combinedAcc);
        System.out.println("combiner:" + combinerInside);
        System.out.println("combine.called=" + (combineCalls[0] > 0));

        // 2. Subject.doAs + SubjectDomainCombiner + principal-based Policy
        final Policy originalPolicy = Policy.getPolicy();
        Policy.setPolicy(new Policy() {
            @Override
            public boolean implies(ProtectionDomain domain, Permission permission) {
                if (domain != null && domain.getCodeSource() != null
                        && "file:/synthetic/subject-worker/".equals(
                                String.valueOf(domain.getCodeSource().getLocation()))) {
                    if (permission instanceof javax.security.auth.AuthPermission
                            && "getSubject".equals(permission.getName())) {
                        return true;
                    }
                    Principal[] principals = domain.getPrincipals();
                    if (principals != null) {
                        for (Principal p : principals) {
                            if ("alice".equals(p.getName())
                                    && permission instanceof PropertyPermission
                                    && "jaas.alice.prop".equals(permission.getName())) {
                                return true;
                            }
                        }
                    }
                    return false;
                }
                return originalPolicy.implies(domain, permission);
            }
        });

        try {
            Class<?> workerClass = DomainHelper.loadInDynamicDomain(
                    SubjectWorkerImpl.class, new URL("file:/synthetic/subject-worker/"));
            final SubjectWorker worker = (SubjectWorker) workerClass.getDeclaredConstructor().newInstance();

            System.out.println("noSubject.principal=" + worker.readSubjectPrincipal());
            System.out.println("noSubject.aliceProp=" + worker.checkProp("jaas.alice.prop"));

            Subject alice = new Subject(
                    true,
                    Collections.<Principal>singleton(new NamedPrincipal("alice")),
                    Collections.emptySet(),
                    Collections.emptySet());
            Subject bob = new Subject(
                    true,
                    Collections.<Principal>singleton(new NamedPrincipal("bob")),
                    Collections.emptySet(),
                    Collections.emptySet());

            String aliceRes = Subject.doAs(alice, new PrivilegedAction<String>() {
                @Override
                public String run() {
                    return worker.readSubjectPrincipal() + ":" + worker.checkProp("jaas.alice.prop")
                            + ":" + worker.checkProp("jaas.other.prop");
                }
            });
            String bobRes = Subject.doAs(bob, new PrivilegedAction<String>() {
                @Override
                public String run() {
                    return worker.readSubjectPrincipal() + ":" + worker.checkProp("jaas.alice.prop");
                }
            });
            System.out.println("alice=" + aliceRes);
            System.out.println("bob=" + bobRes);
        } finally {
            Policy.setPolicy(originalPolicy);
        }
    }
}
