import support.Checks;

public class Test {
    static class Base {
        final String observed;

        Base() {
            this.observed = describe();
        }

        String describe() {
            return "Base";
        }
    }

    static class Sub extends Base {
        final int value;

        Sub(int value) {
            if (value <= 0) {
                throw new IllegalArgumentException("must be positive");
            }
            // JEP 513: initialize subclass field BEFORE super() so Base's virtual call sees it!
            this.value = value;
            super();
        }

        Sub(String numeric) {
            int parsed = Integer.parseInt(numeric.trim());
            this(parsed * 2);
        }

        @Override
        String describe() {
            return "Sub:" + value;
        }
    }

    public static void main(String[] args) {
        Sub s1 = new Sub(21);
        Checks.assertEquals(s1.value, 21, "field set before super()");
        Checks.assertEquals(s1.observed, "Sub:21", "Base constructor observed pre-initialized subclass field");

        Sub s2 = new Sub(" 15 ");
        Checks.assertEquals(s2.value, 30, "prologue before this(...)");
        Checks.assertEquals(s2.observed, "Sub:30", "delegated prologue observed");

        Checks.assertThrows(IllegalArgumentException.class, () -> new Sub(0), "prologue validation throws before super()");
        Checks.assertThrows(NumberFormatException.class, () -> new Sub("bad"), "this() prologue throws");

        System.out.println("JLS.8.8.FLEXIBLE_CTORS_DEEP passed");
    }
}
