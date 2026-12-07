import java.util.ListResourceBundle;
import java.util.ResourceBundle;

public class Test {
    static final class SampleBundle extends ListResourceBundle {
        @Override
        protected Object[][] getContents() {
            return new Object[][] {
                { "greeting", "hello-{0}" }
            };
        }
    }

    public static void main(String[] args) {
        System.LoggerFinder finder = System.LoggerFinder.getLoggerFinder();
        System.out.println("FINDER_NONNULL:" + (finder != null));
        System.Logger logger = System.getLogger("conformance.system.logger");
        System.out.println("NAME:" + logger.getName());
        System.out.println("ERROR_ENABLED:" + logger.isLoggable(System.Logger.Level.ERROR));
        System.out.println("OFF_ENABLED:" + logger.isLoggable(System.Logger.Level.OFF));

        ResourceBundle bundle = new SampleBundle();
        System.Logger localized = System.getLogger("conformance.system.localized", bundle);
        System.out.println("LOCALIZED_NAME:" + localized.getName());
        localized.log(System.Logger.Level.TRACE, "greeting", "world");
        System.out.println("OK");
    }
}
