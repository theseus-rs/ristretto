import java.util.Locale;

public class Test {
    public static void main(String[] args) {
        // Special casing: German sharp-s, Turkish dotted/dotless I, Greek final sigma.
        System.out.println("SHARP_S:" + "\u00DF".toUpperCase(Locale.ROOT));
        System.out.println("TR_UPPER:" + "i".toUpperCase(new Locale("tr", "TR")));
        System.out.println("TR_LOWER:" + "I".toLowerCase(new Locale("tr", "TR")));
        System.out.println("GR_LOWER:" + "\u03A3\u039F\u03A3".toLowerCase(Locale.ROOT));
        System.out.println("TITLE:" + Character.toTitleCase('\u01F3'));

        // Supplementary code point handling (U+10400 DESERET CAPITAL LETTER LONG I <-> U+10428)
        int upper = 0x10400;
        int lower = Character.toLowerCase(upper);
        System.out.println("SUPP_LOWER:" + Integer.toHexString(lower));
        System.out.println("SUPP_UPPER:" + Integer.toHexString(Character.toUpperCase(lower)));
        System.out.println("SUPP_IS_UPPER:" + Character.isUpperCase(upper) + "|IS_LOWER:" + Character.isLowerCase(lower));
        System.out.println("BLOCK:" + Character.UnicodeBlock.of(upper));
        System.out.println("SCRIPT:" + Character.UnicodeScript.of(upper));

        String pair = new String(Character.toChars(upper));
        System.out.println("STR_LEN:" + pair.length() + "|CP_COUNT:" + pair.codePointCount(0, pair.length()));
        System.out.println("STR_LOWER_CP:" + Integer.toHexString(pair.toLowerCase(Locale.ROOT).codePointAt(0)));
    }
}
