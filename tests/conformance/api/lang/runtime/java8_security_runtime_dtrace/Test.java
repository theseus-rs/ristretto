import com.sun.tracing.ProviderFactory;
import java.security.AccessControlContext;
import java.security.AccessController;
import java.security.PrivilegedAction;

public class Test {
    static class InspectingSecurityManager extends SecurityManager {
        Class<?>[] classes() {
            return getClassContext();
        }

        int depthOf(String name) {
            return classDepth(name);
        }

        boolean hasClass(String name) {
            return inClass(name);
        }

        ClassLoader loader() {
            return currentClassLoader();
        }

        Class<?> loadedClass() {
            return currentLoadedClass();
        }

        int loaderDepth() {
            return classLoaderDepth();
        }

        boolean hasLoader() {
            return inClassLoader();
        }
    }

    public static void main(String[] args) {
        InspectingSecurityManager sm = new InspectingSecurityManager();

        Class<?>[] ctx = sm.classes();
        boolean sawTest = false;
        for (Class<?> c : ctx) {
            if (c == Test.class) {
                sawTest = true;
                break;
            }
        }
        System.out.println("ctx.hasTest=" + sawTest);
        System.out.println("depth.test.nonNeg=" + (sm.depthOf("Test") >= 0));
        System.out.println("depth.missing=" + sm.depthOf("no.such.MissingClass"));
        System.out.println("inClass.test=" + sm.hasClass("Test"));
        System.out.println("inClass.missing=" + sm.hasClass("no.such.MissingClass"));
        System.out.println("loader.nonNull=" + (sm.loader() != null));
        System.out.println("loadedClass.nonNull=" + (sm.loadedClass() != null));
        System.out.println("loaderDepth.nonNeg=" + (sm.loaderDepth() >= 0));
        System.out.println("inClassLoader=" + sm.hasLoader());

        Runtime.getRuntime().traceInstructions(false);
        Runtime.getRuntime().traceMethodCalls(false);
        System.out.println("runtime.trace.ok=true");

        Compiler.enable();
        Compiler.disable();
        System.out.println("compiler.command=" + Compiler.command(null));
        System.out.println("compiler.compileClass=" + Compiler.compileClass(Test.class));
        System.out.println("compiler.compileClasses=" + Compiler.compileClasses("Test"));

        ProviderFactory factory = ProviderFactory.getDefaultFactory();
        System.out.println("dtrace.factory.nonNull=" + (factory != null));

        AccessControlContext acc = AccessController.getContext();
        System.out.println("acc.nonNull=" + (acc != null));
        String value = AccessController.doPrivileged(new PrivilegedAction<String>() {
            @Override
            public String run() {
                return "privileged-ok";
            }
        });
        System.out.println("acc.privileged=" + value);
    }
}
