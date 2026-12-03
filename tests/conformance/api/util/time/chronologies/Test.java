import java.time.LocalDate;
import java.time.chrono.*;
import support.Checks;

public class Test {
    public static void main(String[] args) {
        LocalDate iso = LocalDate.of(2024, 5, 15);
        Chronology[] chronos = new Chronology[]{
            IsoChronology.INSTANCE,
            JapaneseChronology.INSTANCE,
            HijrahChronology.INSTANCE,
            MinguoChronology.INSTANCE,
            ThaiBuddhistChronology.INSTANCE
        };
        for (Chronology chrono : chronos) {
            ChronoLocalDate d = chrono.date(iso);
            LocalDate back = LocalDate.from(d);
            Checks.assertEquals(back, iso, "round-trip chronology " + chrono.getId());
        }
        Checks.assertEquals(ThaiBuddhistDate.from(iso).get(java.time.temporal.ChronoField.YEAR), 2024 + 543, "ThaiBuddhist year");
        Checks.assertEquals(MinguoDate.from(iso).get(java.time.temporal.ChronoField.YEAR), 2024 - 1911, "Minguo year");

        System.out.println("API.TIME.CHRONOLOGIES passed");
    }
}
