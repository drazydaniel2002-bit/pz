package zombie.core;

public class Core {
    private static final Core instance = new Core();
    private final GameVersion oldest = new GameVersion(42, 0, 0, "");
    private final GameVersion gameVersion = new GameVersion(42, 230, 7, " fake");

    public static Core getInstance() {
        return instance;
    }

    public GameVersion getGameVersion() {
        return this.gameVersion;
    }
}
