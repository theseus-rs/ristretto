import java.util.ArrayList;
import java.util.List;
import java.util.logging.Handler;
import java.util.logging.Level;
import java.util.logging.LogRecord;
import java.util.logging.Logger;

public class Test {
    public static void main(String[] args) {
        final List<String> callers = new ArrayList<String>();
        Logger logger = Logger.getLogger("conformance.infer.caller");
        logger.setUseParentHandlers(false);
        logger.setLevel(Level.ALL);
        Handler h = new Handler() {
            @Override
            public void publish(LogRecord record) {
                callers.add(record.getSourceClassName() + "#" + record.getSourceMethodName());
            }
            @Override public void flush() {}
            @Override public void close() {}
        };
        logger.addHandler(h);
        try {
            logger.info("direct");
            Runnable r = () -> logger.info("from-lambda");
            r.run();
        } finally {
            logger.removeHandler(h);
        }
        boolean directOk = callers.get(0).startsWith("Test#main");
        boolean lambdaSkipsSynthetic = !callers.get(1).contains("$$Lambda");
        System.out.println("DIRECT_OK:" + directOk + "|LAMBDA_CLEAN:" + lambdaSkipsSynthetic);
    }
}
