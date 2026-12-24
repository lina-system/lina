// These are compiled into signed code, never loaded from user-writable bundle resources.
// CuaDriverTests verifies agreement with app/cua-driver.pin.
public enum CuaDriverPin {
    public static let version = "0.84.1"
    static let identifier = "cua-driver"
    static let team = "YCK386LBJ7"
    static let cdhash = "12d82e9efdbca7febe1a36a140946ed43f17947c"
    static let requirement = "identifier \"\(identifier)\" and anchor apple generic and certificate leaf[subject.OU] = \"\(team)\""
}
