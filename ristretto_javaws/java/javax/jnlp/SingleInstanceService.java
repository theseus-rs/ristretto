package javax.jnlp;

public interface SingleInstanceService {
    void addSingleInstanceListener(SingleInstanceListener sil);

    void removeSingleInstanceListener(SingleInstanceListener sil);
}
