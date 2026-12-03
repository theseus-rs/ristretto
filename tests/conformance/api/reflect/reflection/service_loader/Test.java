import java.io.*;
import java.net.*;
import java.nio.charset.StandardCharsets;
import java.util.*;
import support.Checks;

public class Test {
    public interface Greeter {
        String greet();
    }

    public static class AlphaGreeter implements Greeter {
        public AlphaGreeter() {}
        @Override public String greet() { return "alpha"; }
    }

    public static class BetaGreeter implements Greeter {
        public BetaGreeter() {}
        @Override public String greet() { return "beta"; }
    }

    public static void main(String[] args) throws Exception {
        final String servicePath = "META-INF/services/" + Greeter.class.getName();
        final byte[] manifestBytes = ("# comment\n" + AlphaGreeter.class.getName() + "\n" + BetaGreeter.class.getName() + "\n")
            .getBytes(StandardCharsets.UTF_8);

        ClassLoader custom = new ClassLoader(Test.class.getClassLoader()) {
            @Override
            public Enumeration<URL> getResources(String name) throws IOException {
                if (servicePath.equals(name)) {
                    URL url = new URL("mem", "", -1, "/" + servicePath, new URLStreamHandler() {
                        @Override
                        protected URLConnection openConnection(URL u) {
                            return new URLConnection(u) {
                                @Override public void connect() {}
                                @Override public InputStream getInputStream() {
                                    return new ByteArrayInputStream(manifestBytes);
                                }
                            };
                        }
                    });
                    return Collections.enumeration(Collections.singletonList(url));
                }
                return super.getResources(name);
            }
        };

        List<String> results = new ArrayList<String>();
        for (Greeter g : ServiceLoader.load(Greeter.class, custom)) {
            results.add(g.greet());
        }
        Checks.assertEquals(results.toString(), "[alpha, beta]", "ServiceLoader discovered providers");
        System.out.println("API.REFLECT.SERVICE_LOADER passed");
    }
}
