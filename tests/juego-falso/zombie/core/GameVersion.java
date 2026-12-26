package zombie.core;

public final class GameVersion {
    private final int number;

    public GameVersion(int major, int minor, int patch, String suffix) {
        this.number = major * 1000 + minor;
    }
}
