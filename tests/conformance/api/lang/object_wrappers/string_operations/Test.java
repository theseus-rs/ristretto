import java.util.*;
import support.Checks;

public class Test {
    public static void main(String[] args) {
        // split limits
        Checks.assertEquals(Arrays.toString("a,b,,".split(",")), "[a, b]", "split default strips trailing empty");
        Checks.assertEquals(Arrays.toString("a,b,,".split(",", -1)), "[a, b, , ]", "split -1 keeps trailing empty");
        Checks.assertEquals(Arrays.toString("a,b,c".split(",", 2)), "[a, b,c]", "split limit 2");

        // replace, regionMatches, compareToIgnoreCase
        Checks.assertEquals("aabaa".replace("aa", "X"), "XbX", "replace literal");
        Checks.assertTrue("HelloWorld".regionMatches(true, 5, "wOrLd", 0, 5), "regionMatches ignoreCase");
        Checks.assertEquals("abc".compareToIgnoreCase("ABC"), 0, "compareToIgnoreCase");

        // Surrogates & codePoints
        String astral = "A\uD83D\uDE00B"; // A + U+1F600 + B
        Checks.assertEquals(astral.length(), 4, "UTF-16 length");
        Checks.assertEquals(astral.codePointCount(0, astral.length()), 3, "codePointCount");
        Checks.assertEquals(astral.codePointAt(1), 0x1F600, "codePointAt");
        int[] cps = astral.codePoints().toArray();
        Checks.assertEquals(Arrays.toString(cps), "[65, 128512, 66]", "codePoints stream");

        // join & StringJoiner
        Checks.assertEquals(String.join("-", "a", "b", "c"), "a-b-c", "String.join");
        StringJoiner sj = new StringJoiner(", ", "[", "]");
        sj.setEmptyValue("EMPTY");
        Checks.assertEquals(sj.toString(), "EMPTY", "empty StringJoiner");
        sj.add("x").add("y");
        Checks.assertEquals(sj.toString(), "[x, y]", "populated StringJoiner");

        // contentEquals, indexOf/lastIndexOf
        Checks.assertTrue("hello".contentEquals(new StringBuilder("hello")), "contentEquals");
        Checks.assertEquals("banana".indexOf("na", 3), 4, "indexOf fromIndex");
        Checks.assertEquals("banana".lastIndexOf("na"), 4, "lastIndexOf");

        System.out.println("API.LANG.STRING_OPERATIONS passed");
    }
}
