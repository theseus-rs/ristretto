import java.lang.reflect.RecordComponent;
public class Test {
    record Pair(int first, String second) {}
    public static void main(String[] args) {
        if (!Pair.class.isRecord()) throw new AssertionError("isRecord");
        RecordComponent[] rc = Pair.class.getRecordComponents();
        if (rc.length != 2 || !"first".equals(rc[0].getName()) || rc[0].getType() != int.class
                || !"second".equals(rc[1].getName()) || rc[1].getType() != String.class) {
            throw new AssertionError("Record attribute components");
        }
        System.out.println("JVMS.4.7.30 passed");
    }
}
