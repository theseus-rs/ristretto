import java.io.IOException;
import java.io.InputStream;
import java.lang.module.ModuleFinder;
import java.lang.module.ModuleReader;
import java.lang.module.ModuleReference;
import java.lang.module.ResolvedModule;
import java.net.URI;
import java.nio.ByteBuffer;
import java.util.Arrays;
import java.util.Optional;
import java.util.Set;
import java.util.stream.Collectors;
import java.util.stream.Stream;

public class Test {
    private static void check(boolean condition, String message) {
        if (!condition) {
            throw new AssertionError(message);
        }
    }

    private static void verifyCafeBabe(byte[] bytes, String label) {
        check(bytes.length > 100, label + " length > 100, got " + bytes.length);
        check((bytes[0] & 0xFF) == 0xCA
            && (bytes[1] & 0xFF) == 0xFE
            && (bytes[2] & 0xFF) == 0xBA
            && (bytes[3] & 0xFF) == 0xBE,
            label + " must start with 0xCAFEBABE");
    }

    private static void verifySystemReference(ModuleReference ref, String moduleName, String resource) throws IOException {
        Optional<URI> loc = ref.location();
        check(loc.isPresent(), moduleName + " location must be present");
        check(URI.create("jrt:/" + moduleName).equals(loc.get()),
            moduleName + " location mismatch: " + loc.get());

        try (ModuleReader reader = ref.open()) {
            Optional<URI> found = reader.find(resource);
            check(found.isPresent(), moduleName + " find(" + resource + ") must be present");
            check(URI.create("jrt:/" + moduleName + "/" + resource).equals(found.get()),
                moduleName + " resource URI mismatch: " + found.get());

            Optional<URI> missing = reader.find("no/such/pkg/Missing12345.class");
            check(missing.isEmpty(), moduleName + " missing resource must be empty");

            byte[] openedBytes;
            Optional<InputStream> streamOpt = reader.open(resource);
            check(streamOpt.isPresent(), moduleName + " open(" + resource + ") must be present");
            try (InputStream in = streamOpt.get()) {
                openedBytes = in.readAllBytes();
            }
            verifyCafeBabe(openedBytes, moduleName + " open(" + resource + ")");

            Optional<ByteBuffer> bufOpt = reader.read(resource);
            check(bufOpt.isPresent(), moduleName + " read(" + resource + ") must be present");
            ByteBuffer buf = bufOpt.get();
            byte[] readBytes = new byte[buf.remaining()];
            buf.get(readBytes);
            reader.release(buf);
            verifyCafeBabe(readBytes, moduleName + " read(" + resource + ")");
            check(Arrays.equals(openedBytes, readBytes),
                moduleName + " open() and read() bytes must match");

            try (Stream<String> listing = reader.list()) {
                Set<String> names = listing.collect(Collectors.toSet());
                check(names.contains(resource), moduleName + " list() must contain " + resource);
                check(names.contains("module-info.class"), moduleName + " list() must contain module-info.class");
            }
        }
    }

    public static void main(String[] args) throws Exception {
        ModuleLayer boot = ModuleLayer.boot();

        ResolvedModule baseResolved = boot.configuration().findModule("java.base").orElseThrow();
        ModuleReference bootBaseRef = baseResolved.reference();
        verifySystemReference(bootBaseRef, "java.base", "java/lang/Object.class");

        ResolvedModule loggingResolved = boot.configuration().findModule("java.logging").orElseThrow();
        ModuleReference bootLoggingRef = loggingResolved.reference();
        verifySystemReference(bootLoggingRef, "java.logging", "java/util/logging/Logger.class");

        ModuleFinder systemFinder = ModuleFinder.ofSystem();
        ModuleReference systemBaseRef = systemFinder.find("java.base").orElseThrow();
        verifySystemReference(systemBaseRef, "java.base", "java/lang/Object.class");
        check(bootBaseRef.location().equals(systemBaseRef.location()),
            "boot and system finder java.base locations must match");

        System.out.println("bootBaseLocation=" + bootBaseRef.location().orElseThrow());
        System.out.println("bootLoggingLocation=" + bootLoggingRef.location().orElseThrow());
        System.out.println("systemBaseLocation=" + systemBaseRef.location().orElseThrow());
        System.out.println("API.MODULES.JPMS_BOOT_MODULE_REFERENCE passed");
    }
}
