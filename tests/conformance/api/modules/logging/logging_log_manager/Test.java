import java.io.*;
import java.nio.charset.StandardCharsets;
import java.util.*;
import java.util.logging.*;
import support.Checks;

public class Test {
    public static void main(String[] args) throws Exception {
        LogManager lm = LogManager.getLogManager();
        Checks.assertTrue(lm != null, "LogManager non-null");

        String cfg = "com.ristretto.cfg.level = FINE\n"
                   + "com.ristretto.custom.prop = custom-val\n";
        lm.readConfiguration(new ByteArrayInputStream(cfg.getBytes(StandardCharsets.UTF_8)));

        Checks.assertEquals(lm.getProperty("com.ristretto.custom.prop"), "custom-val", "custom property");
        Logger logger = Logger.getLogger("com.ristretto.cfg");
        Checks.assertEquals(logger.getLevel(), Level.FINE, "configured logger level");

        boolean found = false;
        Enumeration<String> names = lm.getLoggerNames();
        while (names.hasMoreElements()) {
            if ("com.ristretto.cfg".equals(names.nextElement())) {
                found = true;
                break;
            }
        }
        Checks.assertTrue(found, "logger registered in LogManager");

        System.out.println("API.MODULES.LOGGING_LOG_MANAGER passed");
    }
}
