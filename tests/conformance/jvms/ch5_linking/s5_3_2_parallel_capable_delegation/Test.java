import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import support.ClassBuilder;

public class Test {
    static final class PeerLoader extends ClassLoader {
        static {
            ClassLoader.registerAsParallelCapable();
        }

        PeerLoader peer;
        final String ownName;
        final byte[] ownBytes;
        final CountDownLatch entered;

        PeerLoader(ClassLoader parent, String ownName, byte[] ownBytes, CountDownLatch entered) {
            super(parent);
            this.ownName = ownName;
            this.ownBytes = ownBytes;
            this.entered = entered;
        }

        @Override
        protected Class<?> loadClass(String name, boolean resolve) throws ClassNotFoundException {
            if (name.equals(ownName)) {
                synchronized (getClassLoadingLock(name)) {
                    Class<?> c = findLoadedClass(name);
                    if (c == null) {
                        entered.countDown();
                        try {
                            entered.await(5, TimeUnit.SECONDS);
                        } catch (InterruptedException ignored) {
                            Thread.currentThread().interrupt();
                        }
                        c = defineClass(name, ownBytes, 0, ownBytes.length);
                    }
                    if (resolve) resolveClass(c);
                    return c;
                }
            }
            if (peer != null && name.equals(peer.ownName)) {
                return peer.loadClass(name, resolve);
            }
            return super.loadClass(name, resolve);
        }
    }

    private static byte[] emptyClass(String name, String superName) {
        return ClassBuilder.of(name).version(52, 0).superClass(superName).withDefaultConstructor().build();
    }

    public static void main(String[] args) throws Exception {
        byte[] aBase = emptyClass("BaseA", "java/lang/Object");
        byte[] bBase = emptyClass("BaseB", "java/lang/Object");

        CountDownLatch latch = new CountDownLatch(2);
        PeerLoader loaderA = new PeerLoader(Test.class.getClassLoader(), "BaseA", aBase, latch);
        PeerLoader loaderB = new PeerLoader(Test.class.getClassLoader(), "BaseB", bBase, latch);
        loaderA.peer = loaderB;
        loaderB.peer = loaderA;

        final String[] results = new String[2];
        Thread t1 = new Thread(() -> {
            try {
                Class<?> ca = loaderA.loadClass("BaseA");
                Class<?> cb = loaderA.loadClass("BaseB");
                results[0] = ca.getName() + "+" + cb.getName();
            } catch (Throwable t) {
                results[0] = "ERR:" + t.getClass().getName();
            }
        });
        Thread t2 = new Thread(() -> {
            try {
                Class<?> cb = loaderB.loadClass("BaseB");
                Class<?> ca = loaderB.loadClass("BaseA");
                results[1] = cb.getName() + "+" + ca.getName();
            } catch (Throwable t) {
                results[1] = "ERR:" + t.getClass().getName();
            }
        });
        t1.start();
        t2.start();
        t1.join(10_000);
        t2.join(10_000);
        System.out.println("T1:" + results[0]);
        System.out.println("T2:" + results[1]);
    }
}
