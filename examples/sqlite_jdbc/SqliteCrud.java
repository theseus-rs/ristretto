import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.PreparedStatement;
import java.sql.ResultSet;
import java.sql.Statement;

public class SqliteCrud {
    public static void main(String[] args) throws Exception {
        try (Connection connection = DriverManager.getConnection("jdbc:sqlite::memory:")) {
            try (Statement statement = connection.createStatement()) {
                statement.execute(
                    "CREATE TABLE items ("
                        + "id INTEGER PRIMARY KEY AUTOINCREMENT, "
                        + "name TEXT NOT NULL, "
                        + "quantity INTEGER NOT NULL)"
                );
            }

            // CREATE
            try (PreparedStatement insert = connection.prepareStatement(
                "INSERT INTO items (name, quantity) VALUES (?, ?)"
            )) {
                insertItem(insert, "espresso", 10);
                insertItem(insert, "ristretto", 25);
                insertItem(insert, "cortado", 5);
            }
            System.out.println("=== After INSERT ===");
            printAll(connection);

            // UPDATE
            try (PreparedStatement update = connection.prepareStatement(
                "UPDATE items SET quantity = ? WHERE name = ?"
            )) {
                update.setInt(1, 42);
                update.setString(2, "ristretto");
                int updated = update.executeUpdate();
                System.out.println("Updated rows: " + updated);
            }
            System.out.println("=== After UPDATE ===");
            printAll(connection);

            // DELETE
            try (PreparedStatement delete = connection.prepareStatement(
                "DELETE FROM items WHERE name = ?"
            )) {
                delete.setString(1, "cortado");
                int deleted = delete.executeUpdate();
                System.out.println("Deleted rows: " + deleted);
            }
            System.out.println("=== After DELETE ===");
            printAll(connection);
        }
    }

    private static void insertItem(PreparedStatement insert, String name, int quantity) throws Exception {
        insert.setString(1, name);
        insert.setInt(2, quantity);
        insert.executeUpdate();
    }

    private static void printAll(Connection connection) throws Exception {
        try (
            Statement query = connection.createStatement();
            ResultSet rs = query.executeQuery("SELECT id, name, quantity FROM items ORDER BY id")
        ) {
            while (rs.next()) {
                System.out.println(
                    "ITEM:" + rs.getInt("id") + ":" + rs.getString("name") + ":" + rs.getInt("quantity")
                );
            }
        }
    }
}
