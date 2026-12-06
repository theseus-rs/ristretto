import java.text.AttributedString;
import java.text.Bidi;
import java.text.BreakIterator;
import java.text.ChoiceFormat;
import java.text.CompactNumberFormat;
import java.text.MessageFormat;
import java.text.Normalizer;
import java.text.NumberFormat;
import java.util.Locale;

public class Test {
    public static void main(String[] args) throws Exception {
        // CompactNumberFormat
        NumberFormat compactShort = NumberFormat.getCompactNumberInstance(Locale.US, NumberFormat.Style.SHORT);
        NumberFormat compactLong = NumberFormat.getCompactNumberInstance(Locale.US, NumberFormat.Style.LONG);
        System.out.println("COMPACT:" + compactShort.format(1500000) + "|" + compactLong.format(2000)
                + "|PARSE:" + compactShort.parse("3K"));
        System.out.println("IS_CNF:" + (compactShort instanceof CompactNumberFormat));

        // ChoiceFormat & MessageFormat
        ChoiceFormat cf = new ChoiceFormat(new double[] { 0, 1, 2 }, new String[] { "zero", "one", "many" });
        System.out.println("CHOICE:" + cf.format(0) + "," + cf.format(1) + "," + cf.format(5));
        System.out.println("MSG:" + MessageFormat.format("{0} has {1,choice,0#no files|1#one file|1<{1,number,integer} files}", "Bob", 3));

        // Normalizer NFC vs NFD
        String composed = "\u00E9";       // é
        String decomposed = "e\u0301";    // e + combining acute
        System.out.println("NFC_EQ:" + composed.equals(Normalizer.normalize(decomposed, Normalizer.Form.NFC)));
        System.out.println("NFD_EQ:" + decomposed.equals(Normalizer.normalize(composed, Normalizer.Form.NFD)));
        System.out.println("NFKC:" + Normalizer.normalize("\uFB01", Normalizer.Form.NFKC)); // fi ligature

        // Bidi
        Bidi bidi = new Bidi("hello \u05E9\u05DC\u05D5\u05DD world", Bidi.DIRECTION_LEFT_TO_RIGHT);
        System.out.println("BIDI_MIXED:" + bidi.isMixed() + "|RUNS:" + bidi.getRunCount());

        // BreakIterator words & AttributedString
        BreakIterator words = BreakIterator.getWordInstance(Locale.US);
        String sentence = "Alpha, beta gamma.";
        words.setText(sentence);
        int count = 0;
        int start = words.first();
        for (int end = words.next(); end != BreakIterator.DONE; start = end, end = words.next()) {
            if (Character.isLetter(sentence.charAt(start))) {
                count++;
            }
        }
        AttributedString as = new AttributedString("styled");
        as.addAttribute(java.text.AttributedCharacterIterator.Attribute.LANGUAGE, Locale.US, 0, 6);
        System.out.println("WORDS:" + count + "|ATTR_RUN:" + as.getIterator().getRunLimit());
    }
}
