import support.Checks;

public class Test {
    static class NullToString {
        @Override
        public String toString() {
            return null;
        }
    }

    public static void main(String[] args) {
        Object nullObj = null;
        Checks.assertEquals("" + nullObj, "null", "null ref");
        Checks.assertEquals("" + new NullToString(), "null", "toString returning null becomes \"null\"");
        Checks.assertEquals("x" + true + (byte) 1 + (short) 2 + 'Z' + 3 + 4L + 1.5f + 2.5d, "xtrue12Z341.52.5", "all primitive conversions");

        // Large concatenation chain (tests StringConcatFactory recipe limits on JDK 11+ and StringBuilder on JDK 8)
        int a = 1, b = 2, c = 3, d = 4, e = 5, f = 6, g = 7, h = 8;
        String big = a + "-" + b + "-" + c + "-" + d + "-" + e + "-" + f + "-" + g + "-" + h + "-"
            + nullObj + "-" + new NullToString() + "-" + (a + b);
        Checks.assertEquals(big, "1-2-3-4-5-6-7-8-null-null-3", "multi-arg concat");

        // Left-associative arithmetic vs concat
        Checks.assertEquals(1 + 2 + "3" + 4 + 5, "3345", "left-associative +");

        System.out.println("JLS.15.18.STRING_CONCAT_CONVERSIONS passed");
    }
}
