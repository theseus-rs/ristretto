import java.security.AccessControlContext;
import java.security.AccessController;
import java.security.AllPermission;

public class Test {
    public interface UntrustedEntry {
        String directCheck();
        String callTrustedNoPriv(TrustedEntry trusted);
        String callTrustedWithPriv(TrustedEntry trusted);
        String selfPrivilegedCheck();
        String lambdaPrivilegedCheck();
        String forgedAccEscalation();
        AccessControlContext captureContext();
    }

    public interface TrustedEntry {
        String noPrivCheck();
        String withPrivCheck();
        String callUntrusted(UntrustedEntry untrusted);
        String withSavedContext(AccessControlContext acc);
        String withLimitedPrivilege(String propName);
        String checkedExceptionWrapped();
        String uncheckedExceptionPassThrough();
        String errorPassThrough();
    }

    @SuppressWarnings("removal")
    public static void main(String[] args) throws Exception {
        Class<?>[] trustedClasses = DomainHelper.loadGroupInStaticDomain(
                new Class<?>[]{
                    TrustedWorker.class,
                    Class.forName(TrustedWorker.class.getName() + "$1"),
                    Class.forName(TrustedWorker.class.getName() + "$2"),
                    Class.forName(TrustedWorker.class.getName() + "$3"),
                    Class.forName(TrustedWorker.class.getName() + "$4"),
                    Class.forName(TrustedWorker.class.getName() + "$5"),
                    Class.forName(TrustedWorker.class.getName() + "$6"),
                },
                "file:/synthetic/trusted/",
                new AllPermission());
        TrustedEntry trusted = (TrustedEntry) trustedClasses[0].getDeclaredConstructor().newInstance();

        Class<?>[] untrustedClasses = DomainHelper.loadGroupInStaticDomain(
                new Class<?>[]{
                    UntrustedWorker.class,
                    Class.forName(UntrustedWorker.class.getName() + "$1"),
                    Class.forName(UntrustedWorker.class.getName() + "$2"),
                },
                "file:/synthetic/untrusted/");
        UntrustedEntry untrusted = (UntrustedEntry) untrustedClasses[0].getDeclaredConstructor().newInstance();

        System.out.println("ac.assertions=" + AccessController.class.desiredAssertionStatus());
        System.out.println("trusted.noPriv=" + trusted.noPrivCheck());
        System.out.println("untrusted.direct=" + untrusted.directCheck());
        System.out.println("untrusted.to.trusted.noPriv=" + untrusted.callTrustedNoPriv(trusted));
        System.out.println("untrusted.to.trusted.withPriv=" + untrusted.callTrustedWithPriv(trusted));
        System.out.println("trusted.to.untrusted=" + trusted.callUntrusted(untrusted));
        System.out.println("untrusted.selfPriv=" + untrusted.selfPrivilegedCheck());
        System.out.println("untrusted.lambdaPriv=" + untrusted.lambdaPrivilegedCheck());
        System.out.println("untrusted.forgedAcc=" + untrusted.forgedAccEscalation());

        AccessControlContext untrustedAcc = untrusted.captureContext();
        System.out.println("trusted.withUntrustedAcc=" + trusted.withSavedContext(untrustedAcc));
        System.out.println("trusted.withTrustedAcc=" + trusted.withSavedContext(AccessController.getContext()));

        System.out.println("limited.allowed=" + trusted.withLimitedPrivilege("sm.limited.allowed"));
        System.out.println("limited.denied=" + trusted.withLimitedPrivilege("sm.limited.other"));

        System.out.println("exc.checked=" + trusted.checkedExceptionWrapped());
        System.out.println("exc.unchecked=" + trusted.uncheckedExceptionPassThrough());
        System.out.println("exc.error=" + trusted.errorPassThrough());

        // Hot loop to exercise JIT compilation and inlining across domain boundaries
        int deniedCount = 0;
        int allowedCount = 0;
        for (int i = 0; i < 500; i++) {
            if ("DENIED".equals(untrusted.callTrustedNoPriv(trusted))) {
                deniedCount++;
            }
            if ("ALLOWED".equals(untrusted.callTrustedWithPriv(trusted))) {
                allowedCount++;
            }
        }
        System.out.println("hot.denied=" + deniedCount);
        System.out.println("hot.allowed=" + allowedCount);
    }
}
