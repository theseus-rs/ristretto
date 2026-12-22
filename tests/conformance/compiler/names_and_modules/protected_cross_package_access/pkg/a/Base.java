package pkg.a;

public class Base {
    protected int secret;

    protected Base(int secret) {
        this.secret = secret;
    }

    protected String tag(String prefix) {
        return prefix + ":" + secret;
    }
}
