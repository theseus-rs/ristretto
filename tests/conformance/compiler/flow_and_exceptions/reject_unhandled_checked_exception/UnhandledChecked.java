import java.io.IOException;

public class UnhandledChecked {
    void broken() {
        throw new IOException("unhandled");
    }
}
