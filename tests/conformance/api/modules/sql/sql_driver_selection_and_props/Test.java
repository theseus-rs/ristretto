import java.lang.reflect.InvocationHandler;
import java.lang.reflect.Method;
import java.lang.reflect.Proxy;
import java.sql.*;
import java.util.Properties;
import java.util.logging.Logger;

public class Test {
    static class StubDriver implements Driver {
        final String prefix;
        final String id;

        StubDriver(String prefix, String id) {
            this.prefix = prefix;
            this.id = id;
        }

        @Override
        public Connection connect(final String url, final Properties info) throws SQLException {
            if (!acceptsURL(url)) return null;
            return (Connection) Proxy.newProxyInstance(
                    Connection.class.getClassLoader(),
                    new Class<?>[] { Connection.class },
                    new InvocationHandler() {
                        @Override
                        public Object invoke(Object proxy, Method method, Object[] args) {
                            if ("getCatalog".equals(method.getName())) {
                                return id + ":" + url + ":" + info.getProperty("user", "-") + ":" + info.getProperty("role", "-");
                            }
                            if ("isClosed".equals(method.getName())) return Boolean.FALSE;
                            return null;
                        }
                    });
        }

        @Override
        public boolean acceptsURL(String url) {
            return url != null && url.startsWith(prefix);
        }

        @Override
        public DriverPropertyInfo[] getPropertyInfo(String url, Properties info) {
            DriverPropertyInfo p1 = new DriverPropertyInfo("user", info != null ? info.getProperty("user") : null);
            p1.required = true;
            DriverPropertyInfo p2 = new DriverPropertyInfo("role", "reader");
            p2.choices = new String[] { "reader", "writer" };
            return new DriverPropertyInfo[] { p1, p2 };
        }

        @Override
        public int getMajorVersion() { return 2; }
        @Override
        public int getMinorVersion() { return 5; }
        @Override
        public boolean jdbcCompliant() { return false; }
        @Override
        public Logger getParentLogger() throws SQLFeatureNotSupportedException {
            throw new SQLFeatureNotSupportedException("no logger");
        }
    }

    public static void main(String[] args) throws Exception {
        Driver dAlpha = new StubDriver("jdbc:alpha:", "ALPHA");
        Driver dBeta = new StubDriver("jdbc:beta:", "BETA");
        DriverManager.registerDriver(dAlpha);
        DriverManager.registerDriver(dBeta);
        try {
            DriverManager.setLoginTimeout(15);
            System.out.println("TIMEOUT:" + DriverManager.getLoginTimeout());

            Driver resolvedA = DriverManager.getDriver("jdbc:alpha://host/db");
            Driver resolvedB = DriverManager.getDriver("jdbc:beta://host/db");
            System.out.println("MATCH:" + (resolvedA == dAlpha) + "," + (resolvedB == dBeta));

            Properties props = new Properties();
            props.setProperty("user", "admin");
            props.setProperty("role", "writer");
            Connection c1 = DriverManager.getConnection("jdbc:alpha://local/main", props);
            Connection c2 = DriverManager.getConnection("jdbc:beta://local/sub", "bob", "pw");
            System.out.println("CONN1:" + c1.getCatalog());
            System.out.println("CONN2:" + c2.getCatalog());

            DriverPropertyInfo[] dpi = resolvedA.getPropertyInfo("jdbc:alpha://local/main", props);
            System.out.println("PROPS:" + dpi.length + ":" + dpi[0].name + "=" + dpi[0].value + "(req=" + dpi[0].required + ")"
                    + "," + dpi[1].name + "=" + dpi[1].value);

            try {
                DriverManager.getConnection("jdbc:unknown://nowhere");
                System.out.println("UNKNOWN:OK");
            } catch (SQLException e) {
                System.out.println("UNKNOWN:SQLE:" + e.getSQLState());
            }
        } finally {
            DriverManager.deregisterDriver(dAlpha);
            DriverManager.deregisterDriver(dBeta);
        }

        try {
            DriverManager.getDriver("jdbc:alpha://host/db");
            System.out.println("AFTER_DEREG:OK");
        } catch (SQLException e) {
            System.out.println("AFTER_DEREG:SQLE:" + e.getSQLState());
        }
    }
}
