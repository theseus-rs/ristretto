import java.lang.invoke.MethodHandle;
import java.lang.invoke.MethodHandles;
import java.lang.invoke.MethodType;

public class Test {
    public static String describeObjects(Object a, Object b, Object c) {
        return typeAndValue(a) + "|" + typeAndValue(b) + "|" + typeAndValue(c);
    }

    public static String describeMixed(Object boxed, int primInt, Object flag, boolean primBool, long primLong) {
        return typeAndValue(boxed) + "|i=" + primInt + "|" + typeAndValue(flag)
                + "|b=" + primBool + "|l=" + primLong;
    }

    private static String typeAndValue(Object o) {
        if (o == null) {
            return "null";
        }
        return o.getClass().getSimpleName() + ":" + o;
    }

    public static void main(String[] args) throws Throwable {
        MethodHandles.Lookup lookup = MethodHandles.lookup();

        // 1. insertArguments with boxed wrappers targeting Object parameters
        MethodHandle descObj = lookup.findStatic(
                Test.class,
                "describeObjects",
                MethodType.methodType(String.class, Object.class, Object.class, Object.class));
        MethodHandle ins1 = MethodHandles.insertArguments(
                descObj, 0, Integer.valueOf(42), Boolean.TRUE, Long.valueOf(99L));
        System.out.println("INS_OBJ:" + (String) ins1.invokeExact());

        MethodHandle ins2 = MethodHandles.insertArguments(
                descObj, 1, Character.valueOf('Z'), Double.valueOf(3.5));
        System.out.println("INS_PARTIAL:" + (String) ins2.invokeExact((Object) Byte.valueOf((byte) 7)));

        // 2. bindTo with boxed Integer targeting Object parameter
        MethodHandle bound = descObj.bindTo(Integer.valueOf(123));
        System.out.println("BIND_OBJ:" + (String) bound.invokeExact((Object) Short.valueOf((short) 5), (Object) Float.valueOf(1.5f)));

        // 3. insertArguments mixing Object and primitive parameters
        MethodHandle descMixed = lookup.findStatic(
                Test.class,
                "describeMixed",
                MethodType.methodType(String.class, Object.class, int.class, Object.class, boolean.class, long.class));
        MethodHandle insMixed = MethodHandles.insertArguments(
                descMixed, 0, Integer.valueOf(11), 22, Boolean.FALSE, true, 333L);
        System.out.println("INS_MIXED:" + (String) insMixed.invokeExact());

        // 4. constant() with Object, Integer, Boolean, and primitive int/boolean types
        MethodHandle constObjInt = MethodHandles.constant(Object.class, Integer.valueOf(77));
        Object c1 = constObjInt.invokeExact();
        System.out.println("CONST_OBJ_INT:" + typeAndValue(c1));

        MethodHandle constObjBool = MethodHandles.constant(Object.class, Boolean.TRUE);
        Object c2 = constObjBool.invokeExact();
        System.out.println("CONST_OBJ_BOOL:" + typeAndValue(c2));

        MethodHandle constBoxInt = MethodHandles.constant(Integer.class, Integer.valueOf(88));
        Integer c3 = (Integer) constBoxInt.invokeExact();
        System.out.println("CONST_BOX_INT:" + typeAndValue(c3));

        MethodHandle constPrimInt = MethodHandles.constant(int.class, 55);
        int c4 = (int) constPrimInt.invokeExact();
        System.out.println("CONST_PRIM_INT:" + c4);

        MethodHandle constPrimBool = MethodHandles.constant(boolean.class, true);
        boolean c5 = (boolean) constPrimBool.invokeExact();
        System.out.println("CONST_PRIM_BOOL:" + c5);
    }
}
