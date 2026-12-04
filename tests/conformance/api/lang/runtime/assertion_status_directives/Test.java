import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.InputStream;
import pkg.a.InA;
import pkg.a.sub.EnabledClass;
import pkg.a.sub.InSub;

public class Test {
    static final class IsolatedLoader extends ClassLoader {
        IsolatedLoader(ClassLoader parent) {
            super(parent);
        }

        Class<?> loadFresh(String binaryName) throws IOException {
            String resource = binaryName.replace('.', '/') + ".class";
            try (InputStream in = getParent().getResourceAsStream(resource)) {
                if (in == null) {
                    throw new IOException("missing resource: " + resource);
                }
                ByteArrayOutputStream out = new ByteArrayOutputStream();
                byte[] buf = new byte[4096];
                int n;
                while ((n = in.read(buf)) != -1) {
                    out.write(buf, 0, n);
                }
                byte[] bytes = out.toByteArray();
                return defineClass(binaryName, bytes, 0, bytes.length);
            }
        }
    }

    private static boolean assertTriggers() {
        try {
            assert false : "expected";
            return false;
        } catch (AssertionError e) {
            return "expected".equals(e.getMessage());
        }
    }

    public static void main(String[] args) throws Exception {
        // Unnamed package enabled via -ea:...
        System.out.println("unnamed.desired=" + Test.class.desiredAssertionStatus());
        System.out.println("unnamed.assert=" + assertTriggers());

        // Package tree enabled via -ea:pkg.a...
        System.out.println("pkg.a.desired=" + InA.class.desiredAssertionStatus());
        System.out.println("pkg.a.assert=" + InA.checkAssert());

        // More-specific subpackage disabled via -da:pkg.a.sub...
        System.out.println("pkg.a.sub.desired=" + InSub.class.desiredAssertionStatus());
        System.out.println("pkg.a.sub.assert=" + InSub.checkAssert());

        // Exact class and nested class override via -ea:pkg.a.sub.EnabledClass
        System.out.println("enabled.desired=" + EnabledClass.class.desiredAssertionStatus());
        System.out.println("enabled.assert=" + EnabledClass.checkAssert());
        System.out.println("enabled.inner.desired=" + EnabledClass.Inner.class.desiredAssertionStatus());
        System.out.println("enabled.inner.assert=" + EnabledClass.Inner.checkAssert());

        // Bootstrap/system class disabled via -dsa
        System.out.println("system.desired=" + String.class.desiredAssertionStatus());

        // Programmatic ClassLoader assertion status APIs exercise ClassLoader.retrieveDirectives().
        IsolatedLoader loader = new IsolatedLoader(Test.class.getClassLoader());
        loader.setDefaultAssertionStatus(false);
        loader.setPackageAssertionStatus("pkg.a.sub", true);
        loader.setClassAssertionStatus("pkg.a.InA", false);

        Class<?> freshInA = loader.loadFresh("pkg.a.InA");
        Class<?> freshInSub = loader.loadFresh("pkg.a.sub.InSub");
        System.out.println("loader.freshInA=" + freshInA.desiredAssertionStatus());
        System.out.println("loader.freshInSub=" + freshInSub.desiredAssertionStatus());

        IsolatedLoader clearedLoader = new IsolatedLoader(Test.class.getClassLoader());
        clearedLoader.clearAssertionStatus();
        Class<?> clearedInA = clearedLoader.loadFresh("pkg.a.InA");
        System.out.println("loader.clearedInA=" + clearedInA.desiredAssertionStatus());

        IsolatedLoader unnamedLoader = new IsolatedLoader(Test.class.getClassLoader());
        unnamedLoader.setPackageAssertionStatus(null, false);
        Class<?> unnamedFresh = unnamedLoader.loadFresh("Test");
        System.out.println("loader.unnamedDisabled=" + unnamedFresh.desiredAssertionStatus());
    }
}
