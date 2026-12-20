import java.sql.Date;
import java.sql.Time;
import java.sql.Timestamp;
import java.time.Instant;
import java.time.LocalDate;
import java.time.LocalDateTime;
import java.time.LocalTime;

public class Test {
    public static void main(String[] args) {
        // 1. Leap year java.sql.Date <-> LocalDate
        Date leap2000 = Date.valueOf("2000-02-29");
        Date leap2024 = Date.valueOf(LocalDate.of(2024, 2, 29));
        System.out.println("LEAP:" + leap2000.toLocalDate() + "|" + leap2024.toLocalDate() + "|CMP=" + Integer.signum(leap2000.compareTo(leap2024)));

        // 2. java.sql.Time <-> LocalTime
        Time t = Time.valueOf("23:59:58");
        System.out.println("TIME:" + t.toLocalTime() + "|" + Time.valueOf(LocalTime.of(0, 0, 1)).toLocalTime());

        // 3. Timestamp fractional-digit parsing (1 to 9 digits) and sub-millisecond ordering
        Timestamp ts1 = Timestamp.valueOf("2024-02-29 12:34:56.1");
        Timestamp ts2 = Timestamp.valueOf("2024-02-29 12:34:56.100000001");
        Timestamp ts3 = Timestamp.valueOf("2024-02-29 12:34:56.999999999");
        System.out.println("TS_NANOS:" + ts1.getNanos() + "," + ts2.getNanos() + "," + ts3.getNanos());
        System.out.println("TS_ORDER:" + ts1.before(ts2) + "," + ts2.after(ts1) + ","
                + Integer.signum(ts1.compareTo(ts2)) + "," + ts1.equals(ts2));
        System.out.println("TS_STR:" + ts1.toString() + "|" + ts2.toString() + "|" + ts3.toString());

        // 4. Timestamp <-> LocalDateTime and Instant
        LocalDateTime ldt = LocalDateTime.of(2025, 6, 15, 8, 9, 10, 123456789);
        Timestamp fromLdt = Timestamp.valueOf(ldt);
        System.out.println("LDT_RT:" + fromLdt.toLocalDateTime().equals(ldt) + ":" + fromLdt.getNanos());

        Instant inst = Instant.ofEpochSecond(1_700_000_000L, 987_654_321);
        Timestamp fromInst = Timestamp.from(inst);
        System.out.println("INST_RT:" + fromInst.toInstant().equals(inst) + ":" + fromInst.getNanos());

        // 5. Nanos bounds validation
        for (int bad : new int[] { -1, 1_000_000_000 }) {
            try {
                ts1.setNanos(bad);
                System.out.println("BAD_NANOS_" + bad + ":OK");
            } catch (IllegalArgumentException e) {
                System.out.println("BAD_NANOS_" + bad + ":IAE");
            }
        }

        // 6. Malformed parse strings
        try {
            Date.valueOf("not-a-date");
            System.out.println("BAD_DATE:OK");
        } catch (IllegalArgumentException e) {
            System.out.println("BAD_DATE:IAE");
        }
        try {
            Timestamp.valueOf("2024-02-29");
            System.out.println("BAD_TS:OK");
        } catch (IllegalArgumentException e) {
            System.out.println("BAD_TS:IAE");
        }
    }
}
