import java.math.BigDecimal;
import java.sql.*;
import java.util.ArrayList;
import java.util.Collections;
import java.util.List;
import javax.sql.rowset.serial.SQLInputImpl;
import javax.sql.rowset.serial.SQLOutputImpl;

public class Test {
    static class PointData implements SQLData {
        int x;
        String label;
        BigDecimal weight;

        PointData() {}
        PointData(int x, String label, BigDecimal weight) {
            this.x = x;
            this.label = label;
            this.weight = weight;
        }

        @Override
        public String getSQLTypeName() {
            return "APP.POINT_T";
        }

        @Override
        public void readSQL(SQLInput stream, String typeName) throws SQLException {
            this.x = stream.readInt();
            this.label = stream.readString();
            this.weight = stream.readBigDecimal();
        }

        @Override
        public void writeSQL(SQLOutput stream) throws SQLException {
            stream.writeInt(x);
            stream.writeString(label);
            stream.writeBigDecimal(weight);
        }
    }

    public static void main(String[] args) throws Exception {
        // 1. SQLOutputImpl -> SQLInputImpl round-trip with SQLData
        java.util.Vector<Object> attrs = new java.util.Vector<Object>();
        SQLOutputImpl out = new SQLOutputImpl(attrs, Collections.<String, Class<?>>emptyMap());
        PointData orig = new PointData(42, "origin", new BigDecimal("12.75"));
        orig.writeSQL(out);

        SQLInputImpl in = new SQLInputImpl(attrs.toArray(), Collections.<String, Class<?>>emptyMap());
        PointData copy = new PointData();
        copy.readSQL(in, orig.getSQLTypeName());
        System.out.println("SQLDATA:" + copy.getSQLTypeName() + ":" + copy.x + ":" + copy.label + ":" + copy.weight + ":WASNULL=" + in.wasNull());

        // 2. SQLException Iterable<Throwable> chaining with causes and subclasses
        SQLException root = new SQLIntegrityConstraintViolationException("dup-key", "23505", 1062);
        SQLException second = new SQLDataException("bad-num", "22003", 1264, new NumberFormatException("nan"));
        SQLException third = new SQLTimeoutException("timed-out", "HYT00", 0);
        root.setNextException(second);
        second.setNextException(third);

        List<String> chain = new ArrayList<String>();
        for (Throwable t : root) {
            if (t instanceof SQLException) {
                SQLException se = (SQLException) t;
                chain.add(se.getClass().getSimpleName() + "(" + se.getSQLState() + "," + se.getErrorCode() + ")");
            } else {
                chain.add(t.getClass().getSimpleName() + "(" + t.getMessage() + ")");
            }
        }
        System.out.println("CHAIN:" + chain);

        // 3. SQLPermission name & implies
        SQLPermission p1 = new SQLPermission("setLog");
        SQLPermission p2 = new SQLPermission("setLog");
        SQLPermission p3 = new SQLPermission("deregisterDriver");
        System.out.println("PERM:" + p1.getName() + ":" + p1.implies(p2) + ":" + p1.implies(p3));
    }
}
