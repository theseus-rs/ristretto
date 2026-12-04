import java.time.*;
import java.time.format.*;
import java.util.Locale;
import support.Checks;

public class Test {
    public static void main(String[] args) {
        DateTimeFormatter fmt = DateTimeFormatter.ofPattern("uuuu/MM/dd HH:mm", Locale.US);
        LocalDateTime dt = LocalDateTime.of(2024, 7, 4, 15, 30);
        String formatted = dt.format(fmt);
        Checks.assertEquals(formatted, "2024/07/04 15:30", "custom format");
        Checks.assertEquals(LocalDateTime.parse(formatted, fmt), dt, "custom parse");

        // Strict vs Smart resolver on Feb 30
        DateTimeFormatter strict = DateTimeFormatter.ofPattern("uuuu-MM-dd").withResolverStyle(ResolverStyle.STRICT);
        DateTimeFormatter smart = DateTimeFormatter.ofPattern("uuuu-MM-dd").withResolverStyle(ResolverStyle.SMART);
        Checks.assertThrows(DateTimeParseException.class, () -> LocalDate.parse("2024-02-30", strict), "strict rejects Feb 30");
        Checks.assertEquals(LocalDate.parse("2024-02-30", smart), LocalDate.of(2024, 2, 29), "smart clamps Feb 30");

        // Locale-specific month formatting
        DateTimeFormatter usMonth = DateTimeFormatter.ofPattern("MMMM d, uuuu", Locale.US);
        Checks.assertEquals(LocalDate.of(2024, 10, 5).format(usMonth), "October 5, 2024", "US month name");
        Checks.assertEquals(DateTimeFormatter.ISO_LOCAL_DATE.format(LocalDate.of(2025, 1, 2)), "2025-01-02", "ISO_LOCAL_DATE");

        System.out.println("API.TIME.FORMATTING_AND_PARSING passed");
    }
}
