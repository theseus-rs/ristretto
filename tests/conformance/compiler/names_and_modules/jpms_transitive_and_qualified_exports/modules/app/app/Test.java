package app;

import api.Greeter;
import api.internal.Token;
import java.util.ServiceLoader;

public class Test {
    public static void main(String[] args) {
        Greeter g = ServiceLoader.load(Greeter.class).findFirst().orElseThrow();
        System.out.println(g.greet("jpms") + "|" + Token.value());
    }
}
