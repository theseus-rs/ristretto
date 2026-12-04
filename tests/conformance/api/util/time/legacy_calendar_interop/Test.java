import java.time.*;
import java.util.*;
import support.Checks;

public class Test {
    public static void main(String[] args) {
        Instant inst = Instant.ofEpochMilli(1_700_000_000_000L);
        Date legacyDate = Date.from(inst);
        Checks.assertEquals(legacyDate.toInstant(), inst, "Date <-> Instant");

        TimeZone tz = TimeZone.getTimeZone("UTC");
        Checks.assertEquals(tz.toZoneId(), ZoneId.of("UTC"), "TimeZone -> ZoneId");

        ZonedDateTime zdt = ZonedDateTime.of(2024, 6, 15, 12, 30, 0, 0, ZoneId.of("UTC"));
        GregorianCalendar cal = GregorianCalendar.from(zdt);
        Checks.assertEquals(cal.get(Calendar.YEAR), 2024, "cal year");
        Checks.assertEquals(cal.get(Calendar.MONTH), Calendar.JUNE, "cal month");
        Checks.assertEquals(cal.get(Calendar.DAY_OF_MONTH), 15, "cal day");
        Checks.assertEquals(cal.toZonedDateTime().toInstant(), zdt.toInstant(), "GregorianCalendar -> ZonedDateTime");

        System.out.println("API.TIME.LEGACY_CALENDAR_INTEROP passed");
    }
}
