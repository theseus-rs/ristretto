import support.Checks;

public class Test {
    enum Color { RED, GREEN, BLUE }

    static String switchString(String s) {
        switch (s) {
            case "Aa": return "Aa"; // Same hashCode as "BB" (2112)!
            case "BB": return "BB";
            default: return "other:" + s;
            case "hello": return "hello";
        }
    }

    static String switchFallthrough(int x) {
        StringBuilder sb = new StringBuilder();
        switch (x) {
            default: sb.append("D");
            case 1: sb.append("1");
            case 2: sb.append("2"); break;
            case 3: sb.append("3");
        }
        return sb.toString();
    }

    static int switchEnum(Color c) {
        switch (c) {
            case RED: return 10;
            case GREEN: return 20;
            case BLUE: return 30;
            default: return -1;
        }
    }

    public static void main(String[] args) {
        Checks.assertEquals(switchString("Aa"), "Aa", "hash collision Aa");
        Checks.assertEquals(switchString("BB"), "BB", "hash collision BB");
        Checks.assertEquals(switchString("hello"), "hello", "case after default");
        Checks.assertEquals(switchString("zz"), "other:zz", "default");
        Checks.assertThrows(NullPointerException.class, () -> switchString(null), "null String switch NPE");

        Checks.assertEquals(switchFallthrough(99), "D12", "default fallthrough");
        Checks.assertEquals(switchFallthrough(1), "12", "case 1 fallthrough");
        Checks.assertEquals(switchFallthrough(2), "2", "case 2 break");
        Checks.assertEquals(switchFallthrough(3), "3", "case 3");

        Checks.assertEquals(switchEnum(Color.RED), 10, "enum RED");
        Checks.assertEquals(switchEnum(Color.BLUE), 30, "enum BLUE");
        Checks.assertThrows(NullPointerException.class, () -> switchEnum(null), "null Enum switch NPE");

        // Empty switch evaluates selector expression
        int[] side = new int[]{0};
        switch (++side[0]) {}
        Checks.assertEquals(side[0], 1, "empty switch evaluates selector");

        System.out.println("JLS.14.11.SWITCH_CLASSIC passed");
    }
}
