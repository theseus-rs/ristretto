import support.Checks;

public class Test {
    static int indexCalls = 0;

    static int nextIndex() {
        indexCalls++;
        return 0;
    }

    public static void main(String[] args) {
        int[] a = new int[]{10, 20};
        indexCalls = 0;
        a[nextIndex()] += 5;
        Checks.assertEquals(indexCalls, 1, "compound assignment evaluates index once");
        Checks.assertEquals(a[0], 15, "a[0] updated");

        // Implicit narrowing conversions per JLS 15.26.2:
        byte b = 120;
        b += 20; // (byte)(120 + 20) = (byte)140 = -116
        Checks.assertEquals(b, (byte) -116, "byte += narrowing");

        short s = 32760;
        s += 100L; // (short)(32760 + 100) = -32676
        Checks.assertEquals(s, (short) -32676, "short += long narrowing");

        char c = 'A';
        c += 2.9; // (char)(65 + 2.9) = 67 = 'C'
        Checks.assertEquals(c, 'C', "char += double narrowing");

        int x = 100;
        x /= 3.5; // (int)(100 / 3.5) = 28
        Checks.assertEquals(x, 28, "int /= double narrowing");

        // String compound assignment evaluates LHS once and converts null:
        String[] sa = new String[]{null};
        indexCalls = 0;
        sa[nextIndex()] += "abc";
        Checks.assertEquals(indexCalls, 1, "String += evaluates index once");
        Checks.assertEquals(sa[0], "nullabc", "null String += value");

        // Bitwise and shift compound assignments:
        int bits = 0xFF;
        bits &= 0x0F;
        bits |= 0xF0;
        bits ^= 0x55;
        bits <<= 2;
        bits >>>= 1;
        Checks.assertEquals(bits, (((0xFF & 0x0F) | 0xF0) ^ 0x55) << 2 >>> 1, "bitwise compound");

        System.out.println("JLS.15.26.COMPOUND_ASSIGNMENT passed");
    }
}
