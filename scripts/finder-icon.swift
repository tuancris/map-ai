import AppKit

let arguments = CommandLine.arguments
guard arguments.count >= 3, let icon = NSImage(contentsOfFile: arguments[1]) else {
    FileHandle.standardError.write(Data("Could not load the Map AI icon.\n".utf8))
    exit(1)
}
for path in arguments.dropFirst(2) {
    guard NSWorkspace.shared.setIcon(icon, forFile: path, options: []) else {
        FileHandle.standardError.write(Data("Could not set the Finder icon for \(path).\n".utf8))
        exit(1)
    }
}
