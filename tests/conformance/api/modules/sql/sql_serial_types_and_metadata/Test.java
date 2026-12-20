import java.io.InputStream;
import java.net.URL;
import java.sql.*;
import java.util.Arrays;
import java.util.Collections;
import java.util.Map;
import javax.sql.rowset.RowSetMetaDataImpl;
import javax.sql.rowset.serial.*;

public class Test {
    static class SimpleArray implements Array {
        private final Object[] elems;
        SimpleArray(Object[] elems) { this.elems = elems; }
        @Override public String getBaseTypeName() { return "VARCHAR"; }
        @Override public int getBaseType() { return Types.VARCHAR; }
        @Override public Object getArray() { return elems.clone(); }
        @Override public Object getArray(Map<String, Class<?>> map) { return elems.clone(); }
        @Override public Object getArray(long index, int count) { return Arrays.copyOfRange(elems, (int) index - 1, (int) index - 1 + count); }
        @Override public Object getArray(long index, int count, Map<String, Class<?>> map) { return getArray(index, count); }
        @Override public ResultSet getResultSet() { return null; }
        @Override public ResultSet getResultSet(Map<String, Class<?>> map) { return null; }
        @Override public ResultSet getResultSet(long index, int count) { return null; }
        @Override public ResultSet getResultSet(long index, int count, Map<String, Class<?>> map) { return null; }
        @Override public void free() {}
    }

    static class SimpleStruct implements Struct {
        @Override public String getSQLTypeName() { return "APP.PAIR"; }
        @Override public Object[] getAttributes() { return new Object[] { Integer.valueOf(7), "seven" }; }
        @Override public Object[] getAttributes(Map<String, Class<?>> map) { return getAttributes(); }
    }

    public static void main(String[] args) throws Exception {
        // 1. SerialArray
        SerialArray sArr = new SerialArray(new SimpleArray(new String[] { "a", "b", "c", "d" }));
        System.out.println("SARR:" + sArr.getBaseTypeName() + ":" + Arrays.toString((Object[]) sArr.getArray())
                + ":SLICE=" + Arrays.toString((Object[]) sArr.getArray(2, 2)));

        // 2. SerialStruct
        SerialStruct sStruct = new SerialStruct(new SimpleStruct(), Collections.<String, Class<?>>emptyMap());
        System.out.println("SSTRUCT:" + sStruct.getSQLTypeName() + ":" + Arrays.toString(sStruct.getAttributes()));

        // 3. SerialDatalink & SerialJavaObject
        SerialDatalink link = new SerialDatalink(new URL("https://example.org/docs"));
        System.out.println("DLINK:" + link.getDatalink().toString());
        SerialJavaObject sjo = new SerialJavaObject("wrapped-serializable");
        System.out.println("SJO:" + sjo.getObject());

        // 4. RowSetMetaDataImpl
        RowSetMetaDataImpl md = new RowSetMetaDataImpl();
        md.setColumnCount(2);
        md.setColumnName(1, "id");
        md.setColumnLabel(1, "ID_COL");
        md.setColumnType(1, Types.INTEGER);
        md.setNullable(1, ResultSetMetaData.columnNoNulls);
        md.setColumnName(2, "price");
        md.setColumnType(2, Types.DECIMAL);
        md.setPrecision(2, 10);
        md.setScale(2, 2);
        System.out.println("MD:" + md.getColumnCount() + ":" + md.getColumnName(1) + "/" + md.getColumnLabel(1)
                + ":T1=" + md.getColumnType(1) + ":N1=" + md.isNullable(1)
                + ":P2=" + md.getPrecision(2) + ":S2=" + md.getScale(2)
                + ":WRAP=" + md.isWrapperFor(ResultSetMetaData.class));

        // 5. SerialBlob position, setBytes, slice binaryStream, truncate
        SerialBlob blob = new SerialBlob(new byte[] { 10, 20, 30, 40, 50, 60 });
        System.out.println("BLOB_POS:" + blob.position(new byte[] { 30, 40 }, 1) + "," + blob.position(new byte[] { 99 }, 1));
        blob.setBytes(3, new byte[] { 33, 44 });
        InputStream slice = blob.getBinaryStream(2, 3);
        byte[] buf = new byte[3];
        int n = slice.read(buf);
        System.out.println("BLOB_SLICE:" + n + ":" + Arrays.toString(buf));
        blob.truncate(4);
        System.out.println("BLOB_TRUNC:" + blob.length() + ":" + Arrays.toString(blob.getBytes(1, (int) blob.length())));
    }
}
