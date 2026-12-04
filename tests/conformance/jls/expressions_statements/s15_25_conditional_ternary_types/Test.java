import support.Checks;

public class Test {
    static boolean flag(boolean b) { return b; }

    public static void main(String[] args) {
        // JLS 15.25.2: Integer and int -> numeric conditional unboxes Integer (throws NPE if null!)
        Integer boxedNull = null;
        Checks.assertThrows(NullPointerException.class, () -> {
            int x = flag(true) ? boxedNull : 0;
            if (x == 99) throw new AssertionError();
        }, "ternary numeric unboxing of null Integer must throw NPE");

        // Integer and Double -> binary numeric promotion to double
        Integer i = Integer.valueOf(5);
        Double d = Double.valueOf(2.5);
        Object promoted = flag(true) ? i : d;
        Checks.assertEquals(promoted.getClass(), Double.class, "Integer : Double promotes to Double");
        Checks.assertEquals(promoted, Double.valueOf(5.0), "promoted value 5.0");

        // Byte and Short -> short
        Byte b = Byte.valueOf((byte) 7);
        Short s = Short.valueOf((short) 8);
        Object bs = flag(true) ? b : s;
        Checks.assertEquals(bs.getClass(), Short.class, "Byte : Short promotes to Short");

        // Reference conditional does NOT unbox null
        Object refCond = flag(true) ? boxedNull : "fallback";
        Checks.assertTrue(refCond == null, "reference ternary preserves null without unboxing");

        System.out.println("JLS.15.25.CONDITIONAL_TERNARY_TYPES passed");
    }
}
