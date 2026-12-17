import java.io.IOException;

public class ResourceFlow {
    static class Resource implements AutoCloseable {
        public void use(boolean fail) throws IOException {
            if (fail) {
                throw new IOException("boom");
            }
        }

        @Override
        public void close() {}
    }

    public static int run(boolean fail) {
        int result = 0;
        try (Resource r = new Resource()) {
            r.use(fail);
            result = 1;
        } catch (IOException | IllegalArgumentException e) {
            result = -1;
        } finally {
            result += 10;
        }
        return result;
    }
}
