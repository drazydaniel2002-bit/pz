package zombie.Lua;

public enum GameFile {
    KEYS("keys.ini"),
    NOTES("folder/notes.txt"),
    SAVED_BUILDS(3),
    ESCAPES("../outside.txt");

    GameFile(String file) {
    }

    GameFile(int number) {
    }
}
