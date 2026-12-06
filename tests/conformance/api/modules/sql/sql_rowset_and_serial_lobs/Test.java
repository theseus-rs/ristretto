import java.nio.charset.StandardCharsets;
import java.sql.BatchUpdateException;
import java.sql.SQLWarning;
import javax.sql.rowset.CachedRowSet;
import javax.sql.rowset.RowSetProvider;
import javax.sql.rowset.serial.SerialBlob;
import javax.sql.rowset.serial.SerialClob;

public class Test {
    public static void main(String[] args) throws Exception {
        byte[] raw = "sql-blob-bytes".getBytes(StandardCharsets.UTF_8);
        SerialBlob blob = new SerialBlob(raw);
        System.out.println("BLOB:" + blob.length() + "|" + new String(blob.getBytes(1, (int) blob.length()), StandardCharsets.UTF_8));

        SerialClob clob = new SerialClob("sql-clob-text".toCharArray());
        System.out.println("CLOB:" + clob.length() + "|" + clob.getSubString(1, (int) clob.length()));

        CachedRowSet crs = RowSetProvider.newFactory().createCachedRowSet();
        crs.setCommand("SELECT 1");
        crs.setMaxRows(10);
        System.out.println("CRS:" + crs.getCommand() + "|" + crs.getMaxRows());

        BatchUpdateException bue = new BatchUpdateException("batch-fail", "23000", 1062, new int[] { 1, -3 });
        SQLWarning w1 = new SQLWarning("w1");
        w1.setNextWarning(new SQLWarning("w2"));
        System.out.println("BUE:" + bue.getUpdateCounts().length + "|WARN:" + w1.getNextWarning().getMessage());
    }
}
