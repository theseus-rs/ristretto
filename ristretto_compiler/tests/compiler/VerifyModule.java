import java.nio.file.*;
import java.util.*;

/**
 * Single-JVM HotSpot {@code -Xverify:all} verifier for compiled JDK module classes loaded via
 * {@code --patch-module <module>=<dir>}.
 */
final class VerifyModule {
    public static void main(String[] args) throws Exception {
        String moduleName = args[0];
        Path classList = Path.of(args[1]);
        ClassLoader loader = ModuleLayer.boot().findLoader(moduleName);
        List<String> names = Files.readAllLines(classList);
        int verified = 0;
        int failures = 0;
        for (String raw : names) {
            String name = raw.trim();
            if (name.isEmpty() || name.equals("module-info") || name.endsWith(".package-info")) {
                continue;
            }
            try {
                Class<?> cls = Class.forName(name, false, loader);
                cls.getDeclaredConstructors();
                cls.getDeclaredMethods();
                cls.getDeclaredFields();
                verified++;
            } catch (VerifyError | ClassFormatError e) {
                failures++;
                if (failures <= 25) {
                    System.err.println("VERIFY FAIL " + name + ": " + e);
                }
            } catch (NoClassDefFoundError | UnsatisfiedLinkError ignored) {
                // Optional external/native dependencies absent from the test runtime are not
                // bytecode verification errors.
            }
        }
        System.out.printf("HotSpot verified %d classes in module %s%n", verified, moduleName);
        if (failures != 0) {
            throw new AssertionError(failures + " HotSpot verification failures in " + moduleName);
        }
    }
}
