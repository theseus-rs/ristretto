package app;

import api.Greeter;
import java.util.*;

public class Main {
    public static void main(String[] args) {
        List<String> results = new ArrayList<>();
        for (Greeter g : ServiceLoader.load(Greeter.class)) {
            results.add(g.greet("JPMS"));
        }
        if (results.size() != 1 || !"Hello, JPMS!".equals(results.get(0))) {
            throw new AssertionError("unexpected providers: " + results);
        }
        System.out.println("API.MODULES.JPMS_SERVICE_LOADER passed");
    }
}
