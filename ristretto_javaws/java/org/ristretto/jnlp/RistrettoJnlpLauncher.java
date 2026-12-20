package org.ristretto.jnlp;

import java.lang.reflect.Method;
import java.net.URL;
import javax.jnlp.ServiceManager;

/**
 * Bootstrap entry point invoked by {@code ristretto_javaws} to register the
 * {@link javax.jnlp.ServiceManagerStub} and launch a JNLP application or installer main class.
 */
public final class RistrettoJnlpLauncher {
    private static volatile RistrettoJnlpServiceStub activeStub;

    private RistrettoJnlpLauncher() {}

    public static void initServices(String codeBaseUrl, boolean offline, String[] cachedParts)
            throws Exception {
        URL cb = (codeBaseUrl != null && !codeBaseUrl.isEmpty()) ? new URL(codeBaseUrl) : null;
        RistrettoJnlpServiceStub stub = new RistrettoJnlpServiceStub(cb, offline, cachedParts);
        activeStub = stub;
        ServiceManager.setServiceManagerStub(stub);
    }

    public static RistrettoJnlpServiceStub getActiveStub() {
        return activeStub;
    }

    public static void launchApplication(
            String codeBaseUrl,
            boolean offline,
            String[] cachedParts,
            String mainClass,
            String[] args)
            throws Exception {
        initServices(codeBaseUrl, offline, cachedParts);
        ClassLoader cl = Thread.currentThread().getContextClassLoader();
        if (cl == null) {
            cl = RistrettoJnlpLauncher.class.getClassLoader();
        }
        Class<?> cls = Class.forName(mainClass, true, cl);
        Method main = cls.getMethod("main", String[].class);
        String[] safeArgs = args != null ? args : new String[0];
        main.invoke(null, new Object[] { safeArgs });
    }
}
