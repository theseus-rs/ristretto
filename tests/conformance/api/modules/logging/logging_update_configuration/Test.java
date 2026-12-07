import java.io.ByteArrayInputStream;
import java.nio.charset.StandardCharsets;
import java.util.logging.Level;
import java.util.logging.LogManager;
import java.util.logging.Logger;

public class Test {
    public static void main(String[] args) throws Exception {
        LogManager lm = LogManager.getLogManager();
        String cfg1 = "conformance.upd.a.level = FINE\nconformance.upd.b.level = WARNING\n";
        lm.readConfiguration(new ByteArrayInputStream(cfg1.getBytes(StandardCharsets.UTF_8)));
        Logger la = Logger.getLogger("conformance.upd.a");
        Logger lb = Logger.getLogger("conformance.upd.b");
        System.out.println("BEFORE:" + la.getLevel() + "|" + lb.getLevel());

        String cfg2 = "conformance.upd.a.level = FINEST\n";
        lm.updateConfiguration(
                new ByteArrayInputStream(cfg2.getBytes(StandardCharsets.UTF_8)),
                key -> (o, n) -> n != null ? n : o);
        System.out.println("AFTER:" + la.getLevel() + "|" + lb.getLevel());
    }
}
