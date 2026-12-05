import java.lang.reflect.Method;
import java.util.Collections;
import java.util.Locale;
import java.util.Map;
import javax.security.auth.Subject;
import javax.security.auth.callback.CallbackHandler;
import javax.security.auth.spi.LoginModule;
import support.Checks;

public class Test {
    public static void main(String[] args) throws Exception {
        String os = System.getProperty("os.name", "").toLowerCase(Locale.ROOT);
        if (os.contains("win")) {
            Class<?> ntClass = Class.forName("com.sun.security.auth.module.NTSystem");
            Object nt = ntClass.getDeclaredConstructor().newInstance();
            String name = (String) ntClass.getMethod("getName").invoke(nt);
            String domain = (String) ntClass.getMethod("getDomain").invoke(nt);
            String userSid = (String) ntClass.getMethod("getUserSID").invoke(nt);
            long token = (Long) ntClass.getMethod("getImpersonationToken").invoke(nt);

            Checks.assertTrue(name != null && !name.isEmpty(), "NTSystem.getName non-empty");
            Checks.assertTrue(domain != null && !domain.isEmpty(), "NTSystem.getDomain non-empty");
            Checks.assertTrue(userSid != null && userSid.startsWith("S-1-"), "NTSystem.getUserSID valid");
            Checks.assertTrue(token != 0L, "NTSystem.getImpersonationToken non-zero");

            Class<?> modClass = Class.forName("com.sun.security.auth.module.NTLoginModule");
            LoginModule mod = (LoginModule) modClass.getDeclaredConstructor().newInstance();
            Subject subject = new Subject();
            mod.initialize(subject, (CallbackHandler) null, Collections.<String, Object>emptyMap(), Collections.<String, Object>emptyMap());
            Checks.assertTrue(mod.login(), "NTLoginModule.login");
            Checks.assertTrue(mod.commit(), "NTLoginModule.commit");
            Checks.assertTrue(!subject.getPrincipals().isEmpty(), "NTLoginModule committed principals");
            Checks.assertTrue(mod.logout(), "NTLoginModule.logout");
        } else {
            Class<?> unixClass = Class.forName("com.sun.security.auth.module.UnixSystem");
            Object unix = unixClass.getDeclaredConstructor().newInstance();
            String username = (String) unixClass.getMethod("getUsername").invoke(unix);
            long uid = (Long) unixClass.getMethod("getUid").invoke(unix);
            long gid = (Long) unixClass.getMethod("getGid").invoke(unix);
            long[] groups = (long[]) unixClass.getMethod("getGroups").invoke(unix);

            Checks.assertTrue(username != null && !username.isEmpty(), "UnixSystem.getUsername non-empty");
            Checks.assertTrue(uid >= 0L, "UnixSystem.getUid non-negative");
            Checks.assertTrue(gid >= 0L, "UnixSystem.getGid non-negative");
            Checks.assertTrue(groups != null && groups.length > 0, "UnixSystem.getGroups non-empty");

            Class<?> modClass = Class.forName("com.sun.security.auth.module.UnixLoginModule");
            LoginModule mod = (LoginModule) modClass.getDeclaredConstructor().newInstance();
            Subject subject = new Subject();
            Map<String, Object> empty = Collections.emptyMap();
            mod.initialize(subject, null, empty, empty);
            Checks.assertTrue(mod.login(), "UnixLoginModule.login");
            Checks.assertTrue(mod.commit(), "UnixLoginModule.commit");
            Checks.assertTrue(subject.getPrincipals().size() >= 3, "UnixLoginModule committed principals");

            boolean sawUser = false;
            for (java.security.Principal p : subject.getPrincipals()) {
                if (username.equals(p.getName())) {
                    sawUser = true;
                }
            }
            Checks.assertTrue(sawUser, "UnixLoginModule Subject contains username principal");
            Checks.assertTrue(mod.logout(), "UnixLoginModule.logout");
            Checks.assertEquals(0, subject.getPrincipals().size(), "UnixLoginModule logout cleared principals");
        }

        System.out.println("API.SECURITY.JAAS_OS_SYSTEM passed");
    }
}
