import java.util.Date;

public class RemovalMix {
    @SuppressWarnings({"deprecation", "removal"})
    public int mixed() {
        Date d = new Date(120, 0, 1);
        Object sm = System.getSecurityManager();
        return d.getYear() + (sm != null ? 1 : 0);
    }
}
