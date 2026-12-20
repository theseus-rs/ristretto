package mid;

import api.Greeter;

public final class DefaultGreeter implements Greeter {
    @Override
    public String greet(String name) {
        return "hello:" + name;
    }
}
