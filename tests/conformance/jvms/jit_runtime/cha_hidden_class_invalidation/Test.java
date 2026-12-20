import java.lang.invoke.MethodHandles;
import java.lang.invoke.MethodHandles.Lookup;
import java.lang.invoke.MethodHandles.Lookup.ClassOption;
import support.ClassBuilder;

/**
 * Verifies Class Hierarchy Analysis (CHA) devirtualization and dynamic invalidation when new
 * subclasses and interface implementors are defined as hidden classes via Lookup.defineHiddenClass.
 */
public class Test {
    public static class Base {
        public int compute(int x) {
            return x * 3 + 1;
        }
    }

    public interface Op {
        int apply(int x);
    }

    public static final class DefaultOp implements Op {
        @Override
        public int apply(int x) {
            return x + 10;
        }
    }

    private static int hotVirtualCall(Base target, int x) {
        return target.compute(x);
    }

    private static int hotInterfaceCall(Op op, int x) {
        return op.apply(x);
    }

    private static byte[] buildHiddenSubclassBytes(String internalName, int multiplier, int delta) {
        return ClassBuilder.of(internalName)
                .majorVersion(61)
                .superClass("Test$Base")
                .withMethod(ClassBuilder.ACC_PUBLIC, "<init>", "()V", 2, 1, c -> c
                        .aload(0)
                        .invokespecial("Test$Base", "<init>", "()V")
                        .returnVoid())
                .withMethod(ClassBuilder.ACC_PUBLIC, "compute", "(I)I", 3, 2, c -> c
                        .iload(1)
                        .iconst(multiplier)
                        .imul()
                        .iconst(delta)
                        .iadd()
                        .ireturn())
                .build();
    }

    private static byte[] buildHiddenInterfaceImplBytes(String internalName, int xorMask) {
        return ClassBuilder.of(internalName)
                .majorVersion(61)
                .addInterface("Test$Op")
                .withDefaultConstructor()
                .withMethod(ClassBuilder.ACC_PUBLIC, "apply", "(I)I", 3, 2, c -> c
                        .iload(1)
                        .iconst(xorMask)
                        .ixor()
                        .ireturn())
                .build();
    }

    public static void main(String[] args) throws Throwable {
        Lookup lookup = MethodHandles.lookup();
        Base base = new Base();
        Op defOp = new DefaultOp();

        // Phase 1: Warm up monomorphic virtual and interface call sites past Tier-2 CHA threshold.
        long vWarm = 0;
        long iWarm = 0;
        for (int i = 0; i < 15000; i++) {
            vWarm += hotVirtualCall(base, i & 63);
            iWarm += hotInterfaceCall(defOp, i & 63);
        }

        // Phase 2: Define a hidden subclass via defineHiddenClass (NESTMATE) to invalidate virtual CHA.
        byte[] sub1Bytes = buildHiddenSubclassBytes("Test$HiddenSub1", 7, 5);
        Class<?> sub1Cls = lookup.defineHiddenClass(sub1Bytes, true, ClassOption.NESTMATE).lookupClass();
        Base hiddenSub1 = (Base) sub1Cls.getDeclaredConstructor().newInstance();

        long vAfter1 = 0;
        for (int i = 0; i < 10000; i++) {
            vAfter1 += hotVirtualCall((i & 1) == 0 ? base : hiddenSub1, i & 63);
        }

        // Phase 3: Define a second hidden subclass (non-nestmate) forcing bimorphic -> megamorphic transition.
        byte[] sub2Bytes = buildHiddenSubclassBytes("Test$HiddenSub2", 11, -3);
        Class<?> sub2Cls = lookup.defineHiddenClass(sub2Bytes, true).lookupClass();
        Base hiddenSub2 = (Base) sub2Cls.getDeclaredConstructor().newInstance();

        long vAfter2 = 0;
        Base[] allBases = new Base[] { base, hiddenSub1, hiddenSub2 };
        for (int i = 0; i < 10000; i++) {
            vAfter2 += hotVirtualCall(allBases[i % 3], i & 63);
        }

        // Phase 4: Define hidden interface implementors to invalidate interface CHA.
        byte[] op1Bytes = buildHiddenInterfaceImplBytes("Test$HiddenOp1", 0x55);
        Class<?> op1Cls = lookup.defineHiddenClass(op1Bytes, true, ClassOption.NESTMATE).lookupClass();
        Op hiddenOp1 = (Op) op1Cls.getDeclaredConstructor().newInstance();

        byte[] op2Bytes = buildHiddenInterfaceImplBytes("Test$HiddenOp2", 0xAA);
        Class<?> op2Cls = lookup.defineHiddenClass(op2Bytes, true, ClassOption.STRONG).lookupClass();
        Op hiddenOp2 = (Op) op2Cls.getDeclaredConstructor().newInstance();

        long iAfter = 0;
        Op[] allOps = new Op[] { defOp, hiddenOp1, hiddenOp2 };
        for (int i = 0; i < 10000; i++) {
            iAfter += hotInterfaceCall(allOps[i % 3], i & 63);
        }

        System.out.println("HIDDEN_FLAGS:" + sub1Cls.isHidden() + "," + sub2Cls.isHidden() + "," + op1Cls.isHidden());
        System.out.println("VWARM:" + vWarm + " VAFTER1:" + vAfter1 + " VAFTER2:" + vAfter2);
        System.out.println("IWARM:" + iWarm + " IAFTER:" + iAfter);
    }
}
