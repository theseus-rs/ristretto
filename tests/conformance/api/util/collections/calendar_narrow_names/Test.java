import java.util.Calendar;
import java.util.GregorianCalendar;
import java.util.Locale;
import java.util.Map;

public class Test {
    public static void main(String[] args) {
        Calendar cal = new GregorianCalendar(2025, Calendar.JANUARY, 15);
        String longJan = cal.getDisplayName(Calendar.MONTH, Calendar.LONG_FORMAT, Locale.US);
        String shortJan = cal.getDisplayName(Calendar.MONTH, Calendar.SHORT_FORMAT, Locale.US);
        String narrowJan = cal.getDisplayName(Calendar.MONTH, Calendar.NARROW_FORMAT, Locale.US);
        Map<String, Integer> narrowMap = cal.getDisplayNames(Calendar.DAY_OF_WEEK, Calendar.NARROW_FORMAT, Locale.US);
        String eraJp = cal.getDisplayName(Calendar.ERA, Calendar.SHORT_FORMAT, Locale.JAPAN);
        System.out.println("MONTH:" + longJan + "|" + shortJan + "|" + narrowJan
                + "|NARROW_DAYS:" + (narrowMap != null && narrowMap.size() >= 5)
                + "|ERA_JP_NONNULL:" + (eraJp != null && !eraJp.isEmpty()));
    }
}
