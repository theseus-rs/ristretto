import java.io.ByteArrayInputStream;
import java.io.ByteArrayOutputStream;
import java.io.DataInputStream;
import java.io.IOException;
import java.io.InputStream;
import java.lang.reflect.Field;
import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;
import java.net.URL;
import java.security.CodeSource;
import java.security.Permissions;
import java.security.ProtectionDomain;
import java.security.cert.Certificate;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.atomic.AtomicBoolean;

public class Test {
    public static class DefinedPayload {
        public static String id() {
            return "defined-ok";
        }
    }

    public static class AnonTemplate {
        public static Object[] operandValues() {
            return new Object[] { 123456, 4.75f, 5000000000L, 19.125d, CharSequence.class };
        }

        public static Object loadPatched() {
            return "CP_PATCH_PLACEHOLDER";
        }
    }

    public static final class LiveToken {
        final String tag;

        LiveToken(String tag) {
            this.tag = tag;
        }
    }

    static final class EmptyLoader extends ClassLoader {
        EmptyLoader(ClassLoader parent) {
            super(parent);
        }
    }

    private static byte[] readClassBytes(Class<?> cls) throws IOException {
        String resource = cls.getName().replace('.', '/') + ".class";
        try (InputStream in = cls.getClassLoader().getResourceAsStream(resource)) {
            if (in == null) {
                throw new IOException("missing resource: " + resource);
            }
            ByteArrayOutputStream out = new ByteArrayOutputStream();
            byte[] buf = new byte[4096];
            int n;
            while ((n = in.read(buf)) != -1) {
                out.write(buf, 0, n);
            }
            return out.toByteArray();
        }
    }

    private static Object[] constantPoolPatches(byte[] classBytes, Object token) throws IOException {
        DataInputStream in = new DataInputStream(new ByteArrayInputStream(classBytes));
        in.readInt(); // magic
        in.readUnsignedShort(); // minor
        in.readUnsignedShort(); // major
        int cpCount = in.readUnsignedShort();
        String[] utf8 = new String[cpCount];
        int[] stringUtf8 = new int[cpCount];
        int[] classUtf8 = new int[cpCount];
        Object[] patches = new Object[cpCount];
        for (int i = 1; i < cpCount; i++) {
            int tag = in.readUnsignedByte();
            switch (tag) {
                case 1:
                    utf8[i] = in.readUTF();
                    if ("operandValues".equals(utf8[i])) patches[i] = "patchedValues";
                    break;
                case 3:
                    if (in.readInt() == 123456) patches[i] = Integer.valueOf(-765432);
                    break;
                case 4:
                    if (in.readFloat() == 4.75f) patches[i] = Float.valueOf(-0.5f);
                    break;
                case 9:
                case 10:
                case 11:
                case 12:
                case 18:
                    in.skipBytes(4);
                    break;
                case 5:
                    if (in.readLong() == 5000000000L) patches[i] = Long.valueOf(-6000000000L);
                    i++;
                    break;
                case 6:
                    if (in.readDouble() == 19.125d) patches[i] = Double.valueOf(-0.125d);
                    i++;
                    break;
                case 7:
                    classUtf8[i] = in.readUnsignedShort();
                    break;
                case 16:
                    in.skipBytes(2);
                    break;
                case 8:
                    stringUtf8[i] = in.readUnsignedShort();
                    break;
                case 15:
                    in.skipBytes(3);
                    break;
                default:
                    throw new IOException("unexpected constant pool tag: " + tag);
            }
        }
        for (int i = 1; i < cpCount; i++) {
            if ("CP_PATCH_PLACEHOLDER".equals(utf8[stringUtf8[i]])) patches[i] = token;
            if ("java/lang/CharSequence".equals(utf8[classUtf8[i]])) patches[i] = StringBuilder.class;
        }
        return patches;
    }

    public static void main(String[] args) throws Exception {
        Class<?> unsafeClass = Class.forName("sun.misc.Unsafe");
        Field theUnsafeField = unsafeClass.getDeclaredField("theUnsafe");
        theUnsafeField.setAccessible(true);
        final Object unsafe = theUnsafeField.get(null);

        Method defineClass = unsafeClass.getMethod(
            "defineClass",
            String.class, byte[].class, int.class, int.class, ClassLoader.class, ProtectionDomain.class
        );
        Method defineAnonymousClass = unsafeClass.getMethod(
            "defineAnonymousClass",
            Class.class, byte[].class, Object[].class
        );
        final Method tryMonitorEnter = unsafeClass.getMethod("tryMonitorEnter", Object.class);
        final Method monitorExit = unsafeClass.getMethod("monitorExit", Object.class);

        // 1. Unsafe.defineClass preserves ProtectionDomain and rejects wrong class names.
        byte[] payloadBytes = readClassBytes(DefinedPayload.class);
        URL location = new URL("file:/synthetic/unsafe-define.jar");
        ProtectionDomain domain = new ProtectionDomain(new CodeSource(location, (Certificate[]) null), new Permissions());
        EmptyLoader loader = new EmptyLoader(Test.class.getClassLoader());
        Class<?> defined = (Class<?>) defineClass.invoke(
            unsafe, DefinedPayload.class.getName(), payloadBytes, 0, payloadBytes.length, loader, domain
        );
        System.out.println("defineClass.pd=" + (defined.getProtectionDomain() == domain));
        System.out.println("defineClass.id=" + defined.getMethod("id").invoke(null));

        boolean wrongNameRejected = false;
        try {
            defineClass.invoke(
                unsafe, "wrong.Name", payloadBytes, 0, payloadBytes.length, new EmptyLoader(Test.class.getClassLoader()), domain
            );
        } catch (InvocationTargetException e) {
            wrongNameRejected = e.getCause() instanceof NoClassDefFoundError;
        }
        System.out.println("defineClass.wrongName=" + wrongNameRejected);

        // 2. Unsafe.defineAnonymousClass applies live-object cpPatches and allows duplicate bytes.
        byte[] anonBytes = readClassBytes(AnonTemplate.class);
        LiveToken tokenA = new LiveToken("alpha");
        LiveToken tokenB = new LiveToken("beta");
        Object[] patchesA = constantPoolPatches(anonBytes, tokenA);
        Object[] patchesB = constantPoolPatches(anonBytes, tokenB);

        Class<?> anonA = (Class<?>) defineAnonymousClass.invoke(unsafe, Test.class, anonBytes, patchesA);
        Class<?> anonB = (Class<?>) defineAnonymousClass.invoke(unsafe, Test.class, anonBytes, patchesB);
        Object[] values = (Object[]) anonA.getMethod("patchedValues").invoke(null);
        System.out.println("anon.operands=" + java.util.Arrays.toString(values));
        System.out.println("anon.distinct=" + (anonA != anonB));
        System.out.println("anon.pd=" + (anonA.getProtectionDomain() == Test.class.getProtectionDomain()));
        System.out.println("anon.patchA=" + (anonA.getMethod("loadPatched").invoke(null) == tokenA));
        System.out.println("anon.patchB=" + (anonB.getMethod("loadPatched").invoke(null) == tokenB));

        // 3. Unsafe.tryMonitorEnter handles null, uncontended, reentrant, and contended locks.
        boolean nullNpe = false;
        try {
            tryMonitorEnter.invoke(unsafe, new Object[] { null });
        } catch (InvocationTargetException e) {
            nullNpe = e.getCause() instanceof NullPointerException;
        }
        System.out.println("tryMonitor.nullNpe=" + nullNpe);

        final Object lock = new Object();
        boolean first = ((Boolean) tryMonitorEnter.invoke(unsafe, lock)).booleanValue();
        boolean reentrant = ((Boolean) tryMonitorEnter.invoke(unsafe, lock)).booleanValue();
        System.out.println("tryMonitor.first=" + first);
        System.out.println("tryMonitor.reentrant=" + reentrant);

        final AtomicBoolean workerWhileHeld = new AtomicBoolean(true);
        final AtomicBoolean workerAfterRelease = new AtomicBoolean(false);
        final CountDownLatch checkedContended = new CountDownLatch(1);
        final CountDownLatch mainReleased = new CountDownLatch(1);
        Thread worker = new Thread(new Runnable() {
            @Override
            public void run() {
                try {
                    workerWhileHeld.set(((Boolean) tryMonitorEnter.invoke(unsafe, lock)).booleanValue());
                    checkedContended.countDown();
                    mainReleased.await();
                    boolean got = ((Boolean) tryMonitorEnter.invoke(unsafe, lock)).booleanValue();
                    workerAfterRelease.set(got);
                    if (got) {
                        monitorExit.invoke(unsafe, lock);
                    }
                } catch (Exception e) {
                    throw new RuntimeException(e);
                }
            }
        });
        worker.start();
        checkedContended.await();
        monitorExit.invoke(unsafe, lock);
        monitorExit.invoke(unsafe, lock);
        mainReleased.countDown();
        worker.join();
        System.out.println("tryMonitor.contended=" + workerWhileHeld.get());
        System.out.println("tryMonitor.afterRelease=" + workerAfterRelease.get());
    }
}
