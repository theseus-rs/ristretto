import java.sql.*;
import java.time.*;
import support.Checks;

public class Test {
    public static void main(String[] args) {
        Date d = Date.valueOf("2025-07-19");
        Checks.assertEquals(d.toString(), "2025-07-19", "Date.valueOf");
        Checks.assertEquals(d.toLocalDate(), LocalDate.of(2025, 7, 19), "Date.toLocalDate");
        Checks.assertEquals(Date.valueOf(LocalDate.of(2024, 2, 29)).toString(), "2024-02-29", "Date leap");

        Time t = Time.valueOf("14:35:09");
        Checks.assertEquals(t.toString(), "14:35:09", "Time.valueOf");
        Checks.assertEquals(t.toLocalTime(), LocalTime.of(14, 35, 9), "Time.toLocalTime");

        Timestamp ts = Timestamp.valueOf("2025-07-19 14:35:09.123456789");
        Checks.assertEquals(ts.getNanos(), 123456789, "Timestamp nanos");
        Checks.assertEquals(ts.toLocalDateTime(), LocalDateTime.of(2025, 7, 19, 14, 35, 9, 123456789), "Timestamp LDT");
        Instant inst = Instant.ofEpochSecond(1_700_000_000L, 987654321);
        Timestamp fromInst = Timestamp.from(inst);
        Checks.assertEquals(fromInst.toInstant(), inst, "Timestamp Instant round-trip");

        Checks.assertEquals(JDBCType.valueOf(Types.VARCHAR), JDBCType.VARCHAR, "JDBCType.VARCHAR");
        Checks.assertEquals(JDBCType.INTEGER.getVendorTypeNumber().intValue(), Types.INTEGER, "JDBCType.INTEGER");
        Checks.assertEquals(JDBCType.TIMESTAMP.getName(), "TIMESTAMP", "JDBCType.TIMESTAMP");

        System.out.println("API.MODULES.SQL_TEMPORAL_TYPES passed");
    }
}
