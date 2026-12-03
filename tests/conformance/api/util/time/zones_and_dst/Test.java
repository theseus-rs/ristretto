import java.time.*;
import support.Checks;

public class Test {
    public static void main(String[] args) {
        ZoneId ny = ZoneId.of("America/New_York");

        // Spring-forward gap: 2024-03-10 02:30 does not exist -> pushed forward to 03:30 EDT (-04:00)
        ZonedDateTime gap = ZonedDateTime.of(LocalDateTime.of(2024, 3, 10, 2, 30), ny);
        Checks.assertEquals(gap.getHour(), 3, "spring-forward adjusted hour");
        Checks.assertEquals(gap.getOffset(), ZoneOffset.ofHours(-4), "spring-forward EDT offset");

        // Fall-back overlap: 2024-11-03 01:30 occurs twice (-04:00 EDT and -05:00 EST)
        ZonedDateTime overlap = ZonedDateTime.of(LocalDateTime.of(2024, 11, 3, 1, 30), ny);
        ZonedDateTime earlier = overlap.withEarlierOffsetAtOverlap();
        ZonedDateTime later = overlap.withLaterOffsetAtOverlap();
        Checks.assertEquals(earlier.getOffset(), ZoneOffset.ofHours(-4), "earlier overlap offset");
        Checks.assertEquals(later.getOffset(), ZoneOffset.ofHours(-5), "later overlap offset");
        Checks.assertEquals(Duration.between(earlier, later).toHours(), 1L, "overlap instants 1 hour apart");

        // OffsetDateTime conversion
        OffsetDateTime odt = later.toOffsetDateTime().withOffsetSameInstant(ZoneOffset.UTC);
        Checks.assertEquals(odt.getHour(), 6, "UTC conversion of 01:30-05:00 is 06:30Z");

        System.out.println("API.TIME.ZONES_AND_DST passed");
    }
}
