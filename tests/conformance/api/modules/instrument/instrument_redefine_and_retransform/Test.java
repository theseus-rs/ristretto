import java.io.ByteArrayOutputStream;
import java.io.InputStream;
import java.lang.instrument.ClassDefinition;
import java.lang.instrument.ClassFileTransformer;
import java.lang.instrument.Instrumentation;
import java.lang.instrument.UnmodifiableClassException;
import java.nio.charset.StandardCharsets;
import java.security.ProtectionDomain;

public class Test {
    static String callHotLoop(int iterations) {
        String last = null;
        for (int i = 0; i < iterations; i++) {
            last = HotCallee.version();
        }
        return last;
    }

    static byte[] loadClassBytes(Class<?> cls) throws Exception {
        String res = cls.getName().replace('.', '/') + ".class";
        try (InputStream in = cls.getClassLoader().getResourceAsStream(res)) {
            if (in == null) {
                throw new IllegalStateException("missing resource: " + res);
            }
            ByteArrayOutputStream out = new ByteArrayOutputStream();
            byte[] buf = new byte[4096];
            int n;
            while ((n = in.read(buf)) >= 0) {
                out.write(buf, 0, n);
            }
            return out.toByteArray();
        }
    }

    public static void main(String[] args) throws Exception {
        Instrumentation inst = RedefineAgent.instrumentation;

        // 1. Warm up caller loop so JIT compiles & inlines HotCallee.version()
        String before = callHotLoop(500);
        System.out.println("hotBefore=" + before);

        // 2. Redefine HotCallee in-place: "VERSION_ONE" -> "VERSION_TWO"
        byte[] origCallee = loadClassBytes(HotCallee.class);
        byte[] v2Callee = PatchUtil.replaceAscii(origCallee, "VERSION_ONE", "VERSION_TWO");
        inst.redefineClasses(new ClassDefinition(HotCallee.class, v2Callee));

        // Re-enter the already-JIT-compiled caller loop: must observe VERSION_TWO!
        String afterRedefine = callHotLoop(500);
        System.out.println("hotAfterRedefine=" + afterRedefine);

        // 3. Retransform HotCallee with a retransformable transformer: "VERSION_TWO" -> "VERSION_THR"
        ClassFileTransformer retransformer = new ClassFileTransformer() {
            @Override
            public byte[] transform(
                ClassLoader loader,
                String className,
                Class<?> classBeingRedefined,
                ProtectionDomain protectionDomain,
                byte[] classfileBuffer
            ) {
                if ("HotCallee".equals(className) && classBeingRedefined == HotCallee.class) {
                    return PatchUtil.replaceAscii(classfileBuffer, "VERSION_TWO", "VERSION_THR");
                }
                return null;
            }
        };
        inst.addTransformer(retransformer, true);
        inst.retransformClasses(HotCallee.class);
        System.out.println("afterRetransform=" + callHotLoop(100));

        // Remove transformer and retransform again -> reverts to base bytes (VERSION_TWO)!
        boolean removed = inst.removeTransformer(retransformer);
        inst.retransformClasses(HotCallee.class);
        System.out.println("removed=" + removed);
        System.out.println("afterRevert=" + callHotLoop(100));

        // 4. EMCP active-stack safety: redefine ActiveTarget while ActiveTarget.runWithHook is on stack
        byte[] origActive = loadClassBytes(ActiveTarget.class);
        byte[] newActive = PatchUtil.replaceAscii(
            PatchUtil.replaceAscii(origActive, "FRAME_OLD_1", "FRAME_NEW_1"),
            "FRAME_OLD_2",
            "FRAME_NEW_2"
        );
        String emcpResult = ActiveTarget.runWithHook(new Runnable() {
            @Override
            public void run() {
                try {
                    inst.redefineClasses(new ClassDefinition(ActiveTarget.class, newActive));
                } catch (Exception e) {
                    throw new RuntimeException(e);
                }
            }
        });
        System.out.println("emcp=" + emcpResult);
        System.out.println("afterEmcpFresh=" + ActiveTarget.secondPart());

        // 5. Error contracts
        boolean unmodArray = false;
        try {
            inst.redefineClasses(new ClassDefinition(int[].class, v2Callee));
        } catch (UnmodifiableClassException e) {
            unmodArray = true;
        }
        System.out.println("unmodArray=" + unmodArray);

        boolean unmodPrim = false;
        try {
            inst.retransformClasses(int.class);
        } catch (UnmodifiableClassException e) {
            unmodPrim = true;
        }
        System.out.println("unmodPrim=" + unmodPrim);

        boolean badFormat = false;
        try {
            inst.redefineClasses(new ClassDefinition(HotCallee.class, new byte[] { 1, 2, 3, 4 }));
        } catch (ClassFormatError e) {
            badFormat = true;
        }
        System.out.println("badFormat=" + badFormat);

        boolean wrongName = false;
        try {
            inst.redefineClasses(new ClassDefinition(HotCallee.class, origActive));
        } catch (NoClassDefFoundError e) {
            wrongName = true;
        }
        System.out.println("wrongName=" + wrongName);

        // A later rejected definition must also preserve the warmed-up first class.
        byte[] guarded = PatchUtil.replaceAscii(loadClassBytes(GuardTarget.class), "GuardTarget", "PlainTarget");
        try {
            inst.redefineClasses(new ClassDefinition(HotCallee.class, origCallee),
                new ClassDefinition(PlainTarget.class, guarded));
            throw new AssertionError("synchronized modifier accepted");
        } catch (UnsupportedOperationException expected) {
            System.out.println("unchangedAfterBatch=" + callHotLoop(500) + "/" + PlainTarget.value());
        }
        // Replacing a native declaration with Java bytecode is permitted.
        byte[] implemented = PatchUtil.replaceAscii(loadClassBytes(PlainTarget.class), "PlainTarget", "AgentTarget");
        inst.redefineClasses(new ClassDefinition(HotCallee.class, origCallee),
            new ClassDefinition(AgentTarget.class, implemented));
        System.out.println("successfulBatch=" + callHotLoop(500) + "/" + AgentTarget.value());

        SchemaTarget existing = new SchemaTarget();
        existing.storedValue = 73;
        byte[] schema = loadClassBytes(SchemaTarget.class);
        for (String[] change : new String[][] {
                {"ParentOne", "ParentTwo"}, {"MarkerOne", "MarkerTwo"},
                {"storedValue", "spareValueX"}, {"current", "renamed"}}) {
            byte[] changedSchema = PatchUtil.replaceAscii(schema, change[0], change[1]);
            try {
                inst.redefineClasses(new ClassDefinition(HotCallee.class, v2Callee),
                        new ClassDefinition(SchemaTarget.class, changedSchema));
                throw new AssertionError("accepted schema change: " + change[0]);
            } catch (UnsupportedOperationException expected) {
                System.out.println("rejected " + change[0] + "=" + existing.current() + "/" + callHotLoop(500));
            }
        }
    }
}

class RedefineAgent {
    static volatile Instrumentation instrumentation;

    public static void premain(String args, Instrumentation inst) {
        instrumentation = inst;
    }
}

final class HotCallee {
    static String version() {
        return "VERSION_ONE";
    }
}

class ActiveTarget {
    static String secondPart() {
        return "FRAME_OLD_2";
    }

    static String runWithHook(Runnable hook) {
        String first = "FRAME_OLD_1";
        hook.run();
        // Still inside the old frame: must read old constant pool entry "FRAME_OLD_2",
        // while calling secondPart() dispatches to the newly redefined method!
        String sameFrameAfter = "FRAME_OLD_2";
        String freshCallAfter = secondPart();
        return first + "|" + sameFrameAfter + "|" + freshCallAfter;
    }
}

class PlainTarget {
    static int value() { return 42; }
}

class GuardTarget {
    static synchronized int value() { return 17; }
}

class ParentOne { }
class ParentTwo { }
interface MarkerOne { }
interface MarkerTwo { }
class SchemaTarget extends ParentOne implements MarkerOne {
    int storedValue;
    int current() { return storedValue; }
}

class AgentTarget {
    static native int value();
}

class PatchUtil {
    static byte[] replaceAscii(byte[] input, String from, String to) {
        byte[] needle = from.getBytes(StandardCharsets.UTF_8);
        byte[] repl = to.getBytes(StandardCharsets.UTF_8);
        byte[] out = input.clone();
        outer:
        for (int i = 0; i <= out.length - needle.length; i++) {
            for (int j = 0; j < needle.length; j++) {
                if (out[i + j] != needle[j]) {
                    continue outer;
                }
            }
            System.arraycopy(repl, 0, out, i, repl.length);
        }
        return out;
    }
}
