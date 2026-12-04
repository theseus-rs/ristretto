import java.text.*;
import java.util.*;
import support.Checks;

public class Test {
    public static void main(String[] args) {
        // Normalizer NFC vs NFD & NFKC
        String composed = "\u00E9"; // é
        String decomposed = "e\u0301";
        Checks.assertEquals(Normalizer.normalize(decomposed, Normalizer.Form.NFC), composed, "NFD -> NFC");
        Checks.assertEquals(Normalizer.normalize(composed, Normalizer.Form.NFD), decomposed, "NFC -> NFD");
        Checks.assertTrue(Normalizer.isNormalized(composed, Normalizer.Form.NFC), "isNormalized NFC");
        Checks.assertEquals(Normalizer.normalize("\uFB01", Normalizer.Form.NFKC), "fi", "NFKC ligature");

        // Collator primary strength ignores case and accents
        Collator col = Collator.getInstance(Locale.US);
        col.setStrength(Collator.PRIMARY);
        Checks.assertEquals(col.compare("cafe", "CAF\u00C9"), 0, "Collator PRIMARY ignores case/accents");
        col.setStrength(Collator.IDENTICAL);
        Checks.assertTrue(col.compare("cafe", "caf\u00E9") != 0, "Collator IDENTICAL distinguishes accents");

        // BreakIterator word count
        BreakIterator words = BreakIterator.getWordInstance(Locale.US);
        String text = "Hello, world!";
        words.setText(text);
        List<String> tokens = new ArrayList<String>();
        int start = words.first();
        for (int end = words.next(); end != BreakIterator.DONE; start = end, end = words.next()) {
            String tok = text.substring(start, end).trim();
            if (!tok.isEmpty() && Character.isLetterOrDigit(tok.charAt(0))) {
                tokens.add(tok);
            }
        }
        Checks.assertEquals(tokens.toString(), "[Hello, world]", "BreakIterator words");

        // Locale BCP-47
        Locale loc = Locale.forLanguageTag("en-US");
        Checks.assertEquals(loc.getLanguage(), "en", "language");
        Checks.assertEquals(loc.getCountry(), "US", "country");
        Checks.assertEquals(loc.toLanguageTag(), "en-US", "toLanguageTag");

        System.out.println("API.TEXT.UNICODE_COLLATION passed");
    }
}
