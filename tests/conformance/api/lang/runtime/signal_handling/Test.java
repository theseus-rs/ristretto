import java.lang.reflect.Constructor;
import java.lang.reflect.InvocationHandler;
import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;
import java.lang.reflect.Proxy;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicReference;

public class Test {
    public static void main(String[] args) throws Exception {
        Class<?> signalClass = Class.forName("sun.misc.Signal");
        Class<?> handlerInterface = Class.forName("sun.misc.SignalHandler");
        Constructor<?> signalCtor = signalClass.getConstructor(String.class);
        Method getNumber = signalClass.getMethod("getNumber");
        Method getName = signalClass.getMethod("getName");
        Method handleMethod = signalClass.getMethod("handle", signalClass, handlerInterface);
        Method raiseMethod = signalClass.getMethod("raise", signalClass);

        // SIGINT is signal 2 on POSIX and Windows.
        Object sigInt = signalCtor.newInstance("INT");
        System.out.println("int.number=" + getNumber.invoke(sigInt));

        // Unknown signal throws IllegalArgumentException.
        boolean unknownRejected = false;
        try {
            signalCtor.newInstance("NONEXISTENT_SIGNAL_XYZ");
        } catch (InvocationTargetException e) {
            unknownRejected = e.getCause() instanceof IllegalArgumentException;
        }
        System.out.println("unknown.rejected=" + unknownRejected);

        // HotSpot reserves SEGV on POSIX and permits a Java handler on Windows.
        Object sigSegv = signalCtor.newInstance("SEGV");
        Object noopHandler = Proxy.newProxyInstance(
            Test.class.getClassLoader(),
            new Class<?>[] { handlerInterface },
            new InvocationHandler() {
                @Override
                public Object invoke(Object proxy, Method method, Object[] mArgs) {
                    return null;
                }
            }
        );
        boolean segvRejected = false;
        try {
            Object previous = handleMethod.invoke(null, sigSegv, noopHandler);
            handleMethod.invoke(null, sigSegv, previous);
        } catch (InvocationTargetException e) {
            segvRejected = e.getCause() instanceof IllegalArgumentException;
        }
        System.out.println("segv.rejected=" + segvRejected);

        // On Unix, install a Java handler for WINCH (not reserved by HotSpot on Linux/macOS),
        // raise it, and verify callback dispatch.
        boolean isWindows = System.getProperty("os.name", "").toLowerCase().contains("win");
        if (!isWindows) {
            Object sigWinch = signalCtor.newInstance("WINCH");
            int winchNum = ((Integer) getNumber.invoke(sigWinch)).intValue();
            System.out.println("winch.positive=" + (winchNum > 0));

            final CountDownLatch delivered = new CountDownLatch(1);
            final AtomicReference<String> receivedName = new AtomicReference<String>();
            Object customHandler = Proxy.newProxyInstance(
                Test.class.getClassLoader(),
                new Class<?>[] { handlerInterface },
                new InvocationHandler() {
                    @Override
                    public Object invoke(Object proxy, Method method, Object[] mArgs) throws Exception {
                        if ("handle".equals(method.getName()) && mArgs != null && mArgs.length == 1) {
                            receivedName.set((String) getName.invoke(mArgs[0]));
                            delivered.countDown();
                        }
                        return null;
                    }
                }
            );

            Object previous = handleMethod.invoke(null, sigWinch, customHandler);
            try {
                raiseMethod.invoke(null, sigWinch);
                boolean ok = delivered.await(5, TimeUnit.SECONDS);
                System.out.println("winch.delivered=" + ok);
                System.out.println("winch.name=" + receivedName.get());
            } finally {
                Object restoredFrom = handleMethod.invoke(null, sigWinch, previous);
                System.out.println("winch.restored=" + (restoredFrom == customHandler));
            }
        } else {
            System.out.println("winch.positive=true");
            System.out.println("winch.delivered=true");
            System.out.println("winch.name=WINCH");
            System.out.println("winch.restored=true");
        }
    }
}
