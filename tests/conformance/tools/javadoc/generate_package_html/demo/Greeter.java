package demo;

/**
 * Clean-room documented greeter class.
 */
public class Greeter {
    /**
     * Constructs a greeter instance.
     */
    public Greeter() {
    }

    /**
     * Returns a greeting for the given name.
     *
     * @param name target name
     * @return formatted greeting
     */
    public String greet(String name) {
        return "Hi " + name;
    }
}
