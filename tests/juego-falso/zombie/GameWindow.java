package zombie;

public final class GameWindow {
    public static int packs;

    public static void init() {
        load("UI", 0);
        load("Emblems", 0);
    }

    public static void enter(boolean big) {
        load("Rungs" + (big ? "2x" : "1x"), 0);
    }

    private static void load(String pack, int flags) {
        packs += pack.length() + flags;
    }
}
