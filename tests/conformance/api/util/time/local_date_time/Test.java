import java.time.*;
import java.time.temporal.*;
import support.Checks;

public class Test {
    public static void main(String[] args) {
        // Leap years
        Checks.assertTrue(LocalDate.of(2000, 2, 29).isLeapYear(), "2000 leap");
        Checks.assertTrue(LocalDate.of(2024, 2, 29).isLeapYear(), "2024 leap");
        Checks.assertFalse(LocalDate.of(1900, 1, 1).isLeapYear(), "1900 not leap");
        Checks.assertThrows(DateTimeException.class, () -> LocalDate.of(2023, 2, 29), "invalid Feb 29");

        // Month-end clamping
        Checks.assertEquals(LocalDate.of(2023, 1, 31).plusMonths(1), LocalDate.of(2023, 2, 28), "non-leap clamp");
        Checks.assertEquals(LocalDate.of(2024, 1, 31).plusMonths(1), LocalDate.of(2024, 2, 29), "leap clamp");

        // TemporalAdjusters & ChronoUnit.between
        LocalDate d = LocalDate.of(2024, 3, 15);
        Checks.assertEquals(d.with(TemporalAdjusters.lastDayOfMonth()), LocalDate.of(2024, 3, 31), "lastDayOfMonth");
        Checks.assertEquals(d.with(TemporalAdjusters.next(DayOfWeek.MONDAY)), LocalDate.of(2024, 3, 18), "next Monday");
        Checks.assertEquals(ChronoUnit.DAYS.between(LocalDate.of(2024, 1, 1), LocalDate.of(2025, 1, 1)), 366L, "leap year days");

        // LocalTime & LocalDateTime
        LocalTime t = LocalTime.of(23, 59, 30).plusSeconds(45);
        Checks.assertEquals(t, LocalTime.of(0, 0, 15), "LocalTime wraps midnight");
        LocalDateTime dt = LocalDateTime.of(2024, 12, 31, 23, 59).plusMinutes(2);
        Checks.assertEquals(dt, LocalDateTime.of(2025, 1, 1, 0, 1), "LocalDateTime year rollover");

        System.out.println("API.TIME.LOCAL_DATE_TIME passed");
    }
}
