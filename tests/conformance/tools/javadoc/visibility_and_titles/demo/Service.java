package demo;

/**
 * Documented service for verifying javadoc visibility and title flags.
 *
 * @author Ristretto
 * @version 1.0
 */
public class Service {
    private int secretCount;

    /**
     * Constructs a new service instance.
     */
    public Service() {
        this.secretCount = 0;
    }

    /**
     * Returns the current count.
     *
     * @return current count value
     */
    public int getCount() {
        return secretCount;
    }

    private void resetInternal() {
        secretCount = 0;
    }
}
