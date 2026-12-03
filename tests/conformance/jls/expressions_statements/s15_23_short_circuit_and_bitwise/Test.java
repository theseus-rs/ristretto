import support.Checks;

public class Test {
    static final StringBuilder log = new StringBuilder();

    static boolean eval(String tag, boolean val) {
        log.append(tag);
        return val;
    }

    static boolean boom(String tag) {
        log.append(tag);
        throw new IllegalStateException(tag);
    }

    public static void main(String[] args) {
        log.setLength(0);
        Checks.assertFalse(eval("A", false) && boom("B"), "false && boom short-circuits");
        Checks.assertEquals(log.toString(), "A", "&& skipped RHS");

        log.setLength(0);
        Checks.assertTrue(eval("A", true) || boom("B"), "true || boom short-circuits");
        Checks.assertEquals(log.toString(), "A", "|| skipped RHS");

        log.setLength(0);
        Checks.assertFalse(eval("A", false) & eval("B", true), "false & true evaluates both");
        Checks.assertEquals(log.toString(), "AB", "& eager");

        log.setLength(0);
        Checks.assertTrue(eval("A", true) | eval("B", false), "true | false evaluates both");
        Checks.assertEquals(log.toString(), "AB", "| eager");

        log.setLength(0);
        Checks.assertTrue(eval("A", true) ^ eval("B", false), "true ^ false");
        Checks.assertFalse(eval("C", true) ^ eval("D", true), "true ^ true");
        Checks.assertEquals(log.toString(), "ABCD", "^ eager");

        System.out.println("JLS.15.23.SHORT_CIRCUIT_AND_BITWISE passed");
    }
}
