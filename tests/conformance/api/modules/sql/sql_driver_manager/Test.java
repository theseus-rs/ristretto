import java.sql.*;
import java.util.*;
import java.util.logging.Logger;
import support.Checks;

public class Test {
    static final class DummyDriver implements Driver {
        @Override
        public Connection connect(String url, Properties info) { return null; }
        @Override
        public boolean acceptsURL(String url) { return url != null && url.startsWith("jdbc:ristretto:"); }
        @Override
        public DriverPropertyInfo[] getPropertyInfo(String url, Properties info) { return new DriverPropertyInfo[0]; }
        @Override
        public int getMajorVersion() { return 1; }
        @Override
        public int getMinorVersion() { return 2; }
        @Override
        public boolean jdbcCompliant() { return false; }
        @Override
        public Logger getParentLogger() throws SQLFeatureNotSupportedException {
            throw new SQLFeatureNotSupportedException();
        }
    }

    public static void main(String[] args) throws Exception {
        Driver drv = new DummyDriver();
        DriverManager.registerDriver(drv);
        try {
            Driver found = DriverManager.getDriver("jdbc:ristretto:mem");
            Checks.assertTrue(found == drv, "DriverManager.getDriver returns registered driver");
            Checks.assertEquals(found.getMajorVersion(), 1, "driver major");
            Checks.assertEquals(found.getMinorVersion(), 2, "driver minor");
        } finally {
            DriverManager.deregisterDriver(drv);
        }

        Checks.assertThrows(SQLException.class, () -> DriverManager.getDriver("jdbc:ristretto:mem"),
            "deregistered driver throws SQLException");

        // SQLException chaining
        SQLException e1 = new SQLException("first", "42000", 101);
        SQLException e2 = new SQLException("second", "42001", 102);
        e1.setNextException(e2);
        List<String> msgs = new ArrayList<>();
        for (Throwable t : e1) {
            msgs.add(t.getMessage());
        }
        Checks.assertEquals(msgs, Arrays.asList("first", "second"), "SQLException iteration");
        Checks.assertEquals(e1.getSQLState(), "42000", "SQLState");
        Checks.assertEquals(e1.getErrorCode(), 101, "errorCode");

        System.out.println("API.MODULES.SQL_DRIVER_MANAGER passed");
    }
}
