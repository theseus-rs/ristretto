import support.Checks;

public class Test {
    public static void main(String[] args) {
        int grin = 0x1F600;
        Checks.assertTrue(Character.isSupplementaryCodePoint(grin), "supplementary");
        Checks.assertTrue(Character.isValidCodePoint(grin), "valid cp");
        Checks.assertFalse(Character.isBmpCodePoint(grin), "not BMP");
        char hi = Character.highSurrogate(grin);
        char lo = Character.lowSurrogate(grin);
        Checks.assertTrue(Character.isHighSurrogate(hi), "high surrogate");
        Checks.assertTrue(Character.isLowSurrogate(lo), "low surrogate");
        Checks.assertEquals(Character.toCodePoint(hi, lo), grin, "toCodePoint");
        char[] pair = Character.toChars(grin);
        Checks.assertEquals(pair.length, 2, "toChars len 2");
        Checks.assertEquals(pair[0], hi, "pair[0]");
        Checks.assertEquals(pair[1], lo, "pair[1]");

        // Identifiers, digits, case
        Checks.assertTrue(Character.isJavaIdentifierStart('$'), "$ start");
        Checks.assertTrue(Character.isJavaIdentifierStart('_'), "_ start");
        Checks.assertFalse(Character.isJavaIdentifierStart('9'), "digit not start");
        Checks.assertTrue(Character.isJavaIdentifierPart('9'), "digit is part");
        Checks.assertEquals(Character.digit('F', 16), 15, "hex digit F");
        Checks.assertEquals(Character.forDigit(15, 16), 'f', "forDigit 15");
        Checks.assertEquals(Character.getNumericValue('7'), 7, "numericValue 7");
        Checks.assertEquals(Character.toUpperCase('ß'), 'ß', "char toUpperCase sharp s");
        Checks.assertEquals(Character.toTitleCase('a'), 'A', "toTitleCase");
        Checks.assertEquals(Character.getType('A'), Character.UPPERCASE_LETTER, "UPPERCASE_LETTER");
        Checks.assertEquals(Character.UnicodeBlock.of('A'), Character.UnicodeBlock.BASIC_LATIN, "BASIC_LATIN");

        System.out.println("API.LANG.CHARACTER_UNICODE passed");
    }
}
