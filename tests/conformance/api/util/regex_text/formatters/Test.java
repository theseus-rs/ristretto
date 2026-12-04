import java.text.*;
import java.util.*;
import support.Checks;

public class Test {
    public static void main(String[] args) throws Exception {
        Checks.assertEquals(String.format(Locale.US, "%2$s=%1$+06d %3$.2f %4$x", 42, "v", 3.14159, 255), "v=+00042 3.14 ff", "String.format");

        DecimalFormat df = new DecimalFormat("#,##0.00", DecimalFormatSymbols.getInstance(Locale.US));
        Checks.assertEquals(df.format(12345.678), "12,345.68", "DecimalFormat format");
        Checks.assertEquals(df.parse("12,345.68").doubleValue(), 12345.68, "DecimalFormat parse");

        SimpleDateFormat sdf = new SimpleDateFormat("yyyy-MM-dd HH:mm", Locale.US);
        sdf.setTimeZone(TimeZone.getTimeZone("UTC"));
        Date d = sdf.parse("2024-08-15 09:45");
        Checks.assertEquals(sdf.format(d), "2024-08-15 09:45", "SimpleDateFormat round-trip");

        MessageFormat mf = new MessageFormat("Hello {0}, you have {1,number,integer} items", Locale.US);
        Checks.assertEquals(mf.format(new Object[]{"Alice", 5}), "Hello Alice, you have 5 items", "MessageFormat");

        ChoiceFormat cf = new ChoiceFormat("0#none|1#one|2#many");
        Checks.assertEquals(cf.format(0), "none", "ChoiceFormat 0");
        Checks.assertEquals(cf.format(1), "one", "ChoiceFormat 1");
        Checks.assertEquals(cf.format(5), "many", "ChoiceFormat 5");

        System.out.println("API.TEXT.FORMATTERS passed");
    }
}
