import java.time.*;
import support.Checks;

public class Test {
    public static void main(String[] args) {
        Instant epoch = Instant.EPOCH;
        Instant later = epoch.plusSeconds(3600).plusNanos(500_000_000L);
        Checks.assertEquals(later.getEpochSecond(), 3600L, "epochSecond");
        Checks.assertEquals(later.getNano(), 500_000_000, "nano");
        Checks.assertEquals(Instant.parse("1970-01-01T01:00:00.500Z"), later, "Instant.parse");

        Duration dur = Duration.between(epoch, later);
        Checks.assertEquals(dur.toString(), "PT1H0.5S", "Duration ISO format");
        Checks.assertEquals(Duration.parse("PT2H30M").toMinutes(), 150L, "Duration.parse");
        Checks.assertEquals(Duration.ofSeconds(-1, 500_000_000).getSeconds(), -1L, "negative duration normalization");

        Period p = Period.of(1, 14, 5).normalized();
        Checks.assertEquals(p.getYears(), 2, "normalized years");
        Checks.assertEquals(p.getMonths(), 2, "normalized months");
        Checks.assertEquals(p.getDays(), 5, "days unchanged");
        Checks.assertEquals(Period.parse("P2Y3M4D"), Period.of(2, 3, 4), "Period.parse");

        Clock fixed = Clock.fixed(later, ZoneOffset.UTC);
        Checks.assertEquals(Instant.now(fixed), later, "Clock.fixed");
        Clock shifted = Clock.offset(fixed, Duration.ofMinutes(10));
        Checks.assertEquals(Instant.now(shifted), later.plusSeconds(600), "Clock.offset");

        System.out.println("API.TIME.INSTANT_DURATION_PERIOD passed");
    }
}
