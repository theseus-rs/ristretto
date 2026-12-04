import java.lang.instrument.ClassFileTransformer;
import java.lang.instrument.Instrumentation;
import java.nio.charset.StandardCharsets;
import java.security.ProtectionDomain;

public class Test {
    public static void main(String[] args) throws Exception {
        Instrumentation inst = PremainAgent.instrumentation;
        System.out.println("premainRan=" + PremainAgent.premainRan);
        System.out.println("agentArgs=" + PremainAgent.agentArgs);
        System.out.println("canRedefine=" + inst.isRedefineClassesSupported());
        System.out.println("canRetransform=" + inst.isRetransformClassesSupported());
        System.out.println("canNativePrefix=" + inst.isNativeMethodPrefixSupported());

        // Trigger lazy loading of TransformedTarget so load-time ClassFileTransformer runs
        String msg = TransformedTarget.message();
        System.out.println("transformedMsg=" + msg);
        System.out.println("reentrantLoaded=" + PremainAgent.reentrantLoaded);

        // Object size invariants
        long objSize = inst.getObjectSize(new Object());
        long smallArr = inst.getObjectSize(new byte[8]);
        long bigArr = inst.getObjectSize(new byte[1024]);
        long intArr = inst.getObjectSize(new int[64]);
        long longArr = inst.getObjectSize(new long[64]);
        System.out.println("sizePositive=" + (objSize > 0));
        System.out.println("sizeBigGtSmall=" + (bigArr > smallArr));
        System.out.println("sizeLongGtInt=" + (longArr > intArr));
        boolean npeOnNullSize = false;
        try {
            inst.getObjectSize(null);
        } catch (NullPointerException e) {
            npeOnNullSize = true;
        }
        System.out.println("npeOnNullSize=" + npeOnNullSize);

        // isModifiableClass
        System.out.println("modTarget=" + inst.isModifiableClass(TransformedTarget.class));
        System.out.println("modInt=" + inst.isModifiableClass(int.class));
        System.out.println("modPrimArray=" + inst.isModifiableClass(int[].class));
        System.out.println("modRefArray=" + inst.isModifiableClass(String[].class));

        // getAllLoadedClasses
        Class<?>[] all = inst.getAllLoadedClasses();
        boolean hasObject = false;
        boolean hasTest = false;
        boolean hasTarget = false;
        boolean hasPrimitive = false;
        for (Class<?> c : all) {
            if (c == Object.class) hasObject = true;
            if (c == Test.class) hasTest = true;
            if (c == TransformedTarget.class) hasTarget = true;
            if (c.isPrimitive()) hasPrimitive = true;
        }
        System.out.println("allHasObject=" + hasObject);
        System.out.println("allHasTest=" + hasTest);
        System.out.println("allHasTarget=" + hasTarget);
        System.out.println("allHasPrimitive=" + hasPrimitive);

        // getInitiatedClasses
        Class<?>[] bootInit = inst.getInitiatedClasses(null);
        boolean bootHasObject = false;
        for (Class<?> c : bootInit) {
            if (c == Object.class) bootHasObject = true;
        }
        Class<?>[] appInit = inst.getInitiatedClasses(Test.class.getClassLoader());
        boolean appHasTest = false;
        for (Class<?> c : appInit) {
            if (c == Test.class) appHasTest = true;
        }
        System.out.println("bootHasObject=" + bootHasObject);
        System.out.println("appHasTest=" + appHasTest);
    }
}

class PremainAgent {
    static volatile boolean premainRan;
    static volatile String agentArgs;
    static volatile Instrumentation instrumentation;
    static volatile boolean reentrantLoaded;

    public static void premain(String args, Instrumentation inst) {
        premainRan = true;
        agentArgs = args;
        instrumentation = inst;

        // Non-retransformable transformer: "BEFORE_STAGE_ONE" -> "AFTER__STAGE_ONE"
        inst.addTransformer(new ClassFileTransformer() {
            @Override
            public byte[] transform(
                ClassLoader loader,
                String className,
                Class<?> classBeingRedefined,
                ProtectionDomain protectionDomain,
                byte[] classfileBuffer
            ) {
                if ("TransformedTarget".equals(className)) {
                    // Trigger re-entrant class loading inside transform()
                    reentrantLoaded = "REENTRANT_OK".equals(ReentrantHelper.tag());
                    return BytePatcher.replaceAscii(
                        classfileBuffer,
                        "BEFORE_STAGE_ONE",
                        "AFTER__STAGE_ONE"
                    );
                }
                return null;
            }
        }, false);

        // Retransformable transformer chained after non-retransformable: "AFTER__STAGE_ONE" -> "AFTER__STAGE_TWO"
        inst.addTransformer(new ClassFileTransformer() {
            @Override
            public byte[] transform(
                ClassLoader loader,
                String className,
                Class<?> classBeingRedefined,
                ProtectionDomain protectionDomain,
                byte[] classfileBuffer
            ) {
                if ("TransformedTarget".equals(className)) {
                    return BytePatcher.replaceAscii(
                        classfileBuffer,
                        "AFTER__STAGE_ONE",
                        "AFTER__STAGE_TWO"
                    );
                }
                return null;
            }
        }, true);
    }
}

class ReentrantHelper {
    static String tag() {
        return "REENTRANT_OK";
    }
}

class TransformedTarget {
    static String message() {
        return "BEFORE_STAGE_ONE";
    }
}

class BytePatcher {
    static byte[] replaceAscii(byte[] input, String from, String to) {
        byte[] needle = from.getBytes(StandardCharsets.UTF_8);
        byte[] repl = to.getBytes(StandardCharsets.UTF_8);
        if (needle.length != repl.length) {
            throw new IllegalArgumentException("length mismatch");
        }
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
