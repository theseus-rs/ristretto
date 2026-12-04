import support.Checks;

public class Test {
    public static void main(String[] args) {
        // Unsigned int & long
        Checks.assertTrue(Integer.compareUnsigned(-1, 1) > 0, "compareUnsigned int");
        Checks.assertEquals(Integer.divideUnsigned(-2, 2), 0x7FFFFFFF, "divideUnsigned int");
        Checks.assertEquals(Integer.remainderUnsigned(-1, 10), 5, "remainderUnsigned int");
        Checks.assertEquals(Integer.toUnsignedString(-1), "4294967295", "toUnsignedString int");
        Checks.assertEquals(Integer.parseUnsignedInt("4294967295"), -1, "parseUnsignedInt");
        Checks.assertEquals(Long.toUnsignedString(-1L), "18446744073709551615", "toUnsignedString long");
        Checks.assertEquals(Long.parseUnsignedLong("18446744073709551615"), -1L, "parseUnsignedLong");
        Checks.assertEquals(Long.divideUnsigned(-1L, 3L), 6148914691236517205L, "divideUnsigned long");
        Checks.assertEquals(Long.remainderUnsigned(-1L, 3L), 0L, "remainderUnsigned long");

        // Bit ops
        Checks.assertEquals(Integer.bitCount(0xF0F0F0F0), 16, "bitCount");
        Checks.assertEquals(Integer.highestOneBit(0x1234), 0x1000, "highestOneBit");
        Checks.assertEquals(Integer.lowestOneBit(0x1230), 0x10, "lowestOneBit");
        Checks.assertEquals(Integer.numberOfLeadingZeros(1), 31, "nlz");
        Checks.assertEquals(Integer.numberOfTrailingZeros(16), 4, "ntz");
        Checks.assertEquals(Integer.reverseBytes(0x12345678), 0x78563412, "reverseBytes");
        Checks.assertEquals(Integer.rotateLeft(0x80000001, 1), 3, "rotateLeft");
        Checks.assertEquals(Integer.rotateRight(3, 1), 0x80000001, "rotateRight");
        Checks.assertEquals(Long.reverseBytes(0x0102030405060708L), 0x0807060504030201L, "long reverseBytes");

        // Radix & hex float parsing
        Checks.assertEquals(Integer.parseInt("zz", 36), 1295, "radix 36");
        Checks.assertEquals(Integer.toString(255, 16), "ff", "toString hex");
        Checks.assertThrows(NumberFormatException.class, () -> Integer.parseInt("2147483648"), "int overflow NFE");
        Checks.assertEquals(Double.toHexString(1.5), "0x1.8p0", "double toHexString");
        Checks.assertEquals(Double.doubleToRawLongBits(Double.parseDouble("0x1.8p0")), Double.doubleToRawLongBits(1.5), "parse hex double");
        Checks.assertEquals(Short.reverseBytes((short) 0x1234), (short) 0x3412, "short reverseBytes");
        Checks.assertEquals(Byte.toUnsignedInt((byte) -1), 255, "byte toUnsignedInt");

        System.out.println("API.LANG.WRAPPER_NUMBERS passed");
    }
}
