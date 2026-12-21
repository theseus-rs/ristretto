import java.util.logging.Logger;

public class ModuleConsumer {
    public static Logger create() {
        return Logger.getLogger("conformance.printmods");
    }
}
