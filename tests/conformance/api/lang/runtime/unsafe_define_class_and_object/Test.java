import java.io.ByteArrayInputStream;
import java.io.ByteArrayOutputStream;
import java.io.DataInputStream;
import java.io.IOException;
import java.io.InputStream;
import java.lang.reflect.Method;
import java.net.URL;
import java.security.CodeSource;
import java.security.Permissions;
import java.security.ProtectionDomain;
import java.security.cert.Certificate;
import jdk.internal.misc.Unsafe;

public class Test {
    public static class DefinedPayload {
        public static String id() {
            return "defined-ok";
        }
    }

    public static class AnonTemplate {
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

    private static int findStringConstantIndex(byte[] classBytes, String target) throws IOException {
        DataInputStream in = new DataInputStream(new ByteArrayInputStream(classBytes));
        in.readInt(); // magic
        in.readUnsignedShort(); // minor
        in.readUnsignedShort(); // major
        int cpCount = in.readUnsignedShort();
        String[] utf8 = new String[cpCount];
        int[] stringUtf8 = new int[cpCount];
        for (int i = 1; i < cpCount; i++) {
            int tag = in.readUnsignedByte();
            switch (tag) {
                case 1:
                    utf8[i] = in.readUTF();
                    break;
                case 3:
                case 4:
                case 9:
                case 10:
                case 11:
                case 12:
                case 17:
                case 18:
                    in.skipBytes(4);
                    break;
                case 5:
                case 6:
                    in.skipBytes(8);
                    i++;
                    break;
                case 7:
                case 16:
                case 19:
                case 20:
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
            if (stringUtf8[i] != 0 && target.equals(utf8[stringUtf8[i]])) {
                return i;
            }
        }
        throw new IllegalStateException("placeholder not found in constant pool");
    }

    public static void main(String[] args) throws Exception {
        Unsafe unsafe = Unsafe.getUnsafe();

        // 1. Unsafe.defineClass preserves ProtectionDomain, rejects wrong names, and validates bounds.
        byte[] payloadBytes = readClassBytes(DefinedPayload.class);
        URL location = new URL("file:/synthetic/jdk-unsafe-define.jar");
        ProtectionDomain domain = new ProtectionDomain(new CodeSource(location, (Certificate[]) null), new Permissions());
        EmptyLoader loader = new EmptyLoader(Test.class.getClassLoader());

        Class<?> defined = unsafe.defineClass(
            DefinedPayload.class.getName(), payloadBytes, 0, payloadBytes.length, loader, domain
        );
        System.out.println("defineClass.pd=" + (defined.getProtectionDomain() == domain));
        System.out.println("defineClass.id=" + defined.getMethod("id").invoke(null));

        boolean wrongNameRejected = false;
        try {
            unsafe.defineClass(
                "wrong.Name", payloadBytes, 0, payloadBytes.length, new EmptyLoader(Test.class.getClassLoader()), domain
            );
        } catch (NoClassDefFoundError e) {
            wrongNameRejected = true;
        }
        System.out.println("defineClass.wrongName=" + wrongNameRejected);

        boolean badBoundsRejected = false;
        try {
            unsafe.defineClass(
                DefinedPayload.class.getName(), payloadBytes, 0, payloadBytes.length + 1, new EmptyLoader(Test.class.getClassLoader()), domain
            );
        } catch (IndexOutOfBoundsException e) {
            badBoundsRejected = true;
        }
        System.out.println("defineClass.badBounds=" + badBoundsRejected);

        // 2. getUncompressedObject on a zeroed native word safely returns null.
        long nullSlot = unsafe.allocateMemory(8L);
        try {
            unsafe.putLong(nullSlot, 0L);
            System.out.println("getUncompressedObject.null=" + (unsafe.getUncompressedObject(nullSlot) == null));
        } finally {
            unsafe.freeMemory(nullSlot);
        }

        // 3. On JDK 11, test Unsafe.defineAnonymousClass with live-object cpPatches.
        Method defineAnonymous = null;
        try {
            defineAnonymous = Unsafe.class.getMethod(
                "defineAnonymousClass", Class.class, byte[].class, Object[].class
            );
        } catch (NoSuchMethodException ignored) {
            // Removed in JDK 17+.
        }
        if (defineAnonymous != null) {
            byte[] anonBytes = readClassBytes(AnonTemplate.class);
            int cpIndex = findStringConstantIndex(anonBytes, "CP_PATCH_PLACEHOLDER");
            LiveToken tokenA = new LiveToken("alpha");
            LiveToken tokenB = new LiveToken("beta");
            Object[] patchesA = new Object[cpIndex + 1];
            patchesA[cpIndex] = tokenA;
            Object[] patchesB = new Object[cpIndex + 1];
            patchesB[cpIndex] = tokenB;

            Class<?> anonA = (Class<?>) defineAnonymous.invoke(unsafe, Test.class, anonBytes, patchesA);
            Class<?> anonB = (Class<?>) defineAnonymous.invoke(unsafe, Test.class, anonBytes, patchesB);
            System.out.println("anon.distinct=" + (anonA != anonB));
            System.out.println("anon.pd=" + (anonA.getProtectionDomain() == Test.class.getProtectionDomain()));
            System.out.println("anon.patchA=" + (anonA.getMethod("loadPatched").invoke(null) == tokenA));
            System.out.println("anon.patchB=" + (anonB.getMethod("loadPatched").invoke(null) == tokenB));
        } else {
            System.out.println("anon.skipped=true");
        }
    }
}
