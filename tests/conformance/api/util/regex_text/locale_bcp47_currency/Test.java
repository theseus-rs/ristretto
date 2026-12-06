import java.util.Arrays;
import java.util.Currency;
import java.util.List;
import java.util.Locale;

public class Test {
    public static void main(String[] args) {
        Locale loc = new Locale.Builder()
                .setLanguage("de")
                .setRegion("DE")
                .setUnicodeLocaleKeyword("ca", "gregory")
                .setUnicodeLocaleKeyword("cu", "eur")
                .build();
        System.out.println("TAG:" + loc.toLanguageTag());
        System.out.println("CA:" + loc.getUnicodeLocaleType("ca") + "|CU:" + loc.getUnicodeLocaleType("cu"));

        Locale fromTag = Locale.forLanguageTag("en-US-u-cu-jpy");
        Currency cur = Currency.getInstance(fromTag);
        System.out.println("TAG_CUR:" + cur.getCurrencyCode() + "|NUM:" + cur.getNumericCode() + "|FRAC:" + cur.getDefaultFractionDigits());

        Currency usd = Currency.getInstance("USD");
        Currency eur = Currency.getInstance("EUR");
        System.out.println("USD:" + usd.getNumericCode() + ":" + usd.getDefaultFractionDigits()
                + "|EUR:" + eur.getNumericCode() + ":" + eur.getDefaultFractionDigits());

        List<Locale.LanguageRange> ranges = Locale.LanguageRange.parse("fr-FR;q=0.9, de-DE;q=0.8, en;q=0.5");
        List<Locale> candidates = Arrays.asList(Locale.US, Locale.GERMANY, Locale.JAPAN);
        Locale best = Locale.lookup(ranges, candidates);
        List<Locale> filtered = Locale.filter(ranges, candidates);
        System.out.println("BEST:" + best.toLanguageTag() + "|FILTERED:" + filtered.size());
    }
}
