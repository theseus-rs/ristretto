import java.lang.reflect.Method;
import java.net.ServerSocket;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Objects;

public class CupsPrinterConfiguration {
    private static Object call(String name, Class<?>[] types, Object... arguments) throws Exception {
        Method method = Class.forName("sun.print.CUPSPrinter").getDeclaredMethod(name, types);
        method.setAccessible(true);
        return method.invoke(null, arguments);
    }

    private static void check(Object expected, Object actual) {
        if (!Objects.deepEquals(expected, actual)) {
            throw new AssertionError("expected " + Arrays.deepToString(new Object[]{expected})
                    + ", got " + Arrays.deepToString(new Object[]{actual}));
        }
    }

    public static void main(String[] args) throws Exception {
        Class<?>[] none = {};
        check(args[0], call("getCupsServer", none));
        check(Integer.parseInt(args[1]), call("getCupsPort", none));
        if (args.length == 2) return;

        Class<?>[] printer = {String.class};
        check("Office", call("getCupsDefaultPrinter", none));
        check(new String[]{"Office", null, "Photo", "draft"}, call("getCupsDefaultPrinters", none));
        check(new String[]{"US Letter", "Letter", "A4", "A4"}, call("getMedia", printer, "Office"));
        check(new String[]{"Top Tray", "Upper"}, call("getOutputBins", printer, "Office"));
        check(new float[]{612, 792, 12, 768, 588, 12, 595, 842, 10, 822, 575, 10, 1},
                call("getPageSizes", printer, "Office"));
        ArrayList<Integer> resolutions = new ArrayList<>();
        call("getResolutions", new Class<?>[]{String.class, ArrayList.class}, "Office", resolutions);
        check(Arrays.asList(600, 600, 300, 600), resolutions);
        try (ServerSocket server = new ServerSocket(0, 1, java.net.InetAddress.getByName("127.0.0.1"))) {
            check(true, call("canConnect", new Class<?>[]{String.class, int.class}, "127.0.0.1", server.getLocalPort()));
        }
    }
}
