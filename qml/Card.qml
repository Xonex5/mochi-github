import QtQuick
import qs.island

// The control center's card: how many are unread with the last ones, and
// how the repositories' CI is. A click on the card opens the page.
Item {
    id: root

    property var payload: null
    readonly property var problem: payload?.problem ?? null
    readonly property var unread: payload?.unread ?? []
    readonly property var repos: payload?.repos ?? []
    readonly property int failing: payload?.failing ?? 0
    readonly property bool ready: payload?.ready ?? false

    implicitHeight: column.implicitHeight

    Column {
        id: column

        anchors.left: parent.left
        anchors.right: parent.right
        spacing: Theme.spaceSmall

        Problem {
            visible: root.problem !== null
            width: parent.width
            problem: root.problem
        }

        Item {
            visible: root.problem === null || root.ready
            width: parent.width
            height: Math.max(words.implicitHeight, refresh.height)

            Column {
                id: words

                anchors.left: parent.left
                anchors.right: refresh.left
                anchors.rightMargin: Theme.spaceSmall
                anchors.verticalCenter: parent.verticalCenter
                spacing: 2

                Text {
                    width: parent.width
                    text: {
                        if (!root.ready)
                            return "Reading GitHub…";
                        const count = root.payload?.count ?? 0;
                        return count === 0 ? "Nothing unread" : `${count}${root.payload?.more ? "+" : ""} unread`;
                    }
                    textFormat: Text.PlainText
                    elide: Text.ElideRight
                    color: Theme.foreground
                    font.pixelSize: Theme.textTitle
                    font.family: Theme.fontFamily
                    font.weight: Theme.weightTitle
                }

                Text {
                    width: parent.width
                    visible: root.repos.length > 0
                    text: {
                        if (root.failing === 1)
                            return `CI fails in ${root.repos[0]?.repo ?? ""}`;
                        if (root.failing > 1)
                            return `CI fails in ${root.failing} repositories`;
                        return root.repos.some(repo => repo.state === "running") ? "CI is running" : "CI is fine";
                    }
                    textFormat: Text.PlainText
                    elide: Text.ElideRight
                    color: root.failing > 0 ? Theme.danger : Theme.muted
                    font.pixelSize: Theme.textCaption
                    font.family: Theme.fontFamily
                }
            }

            IconButton {
                id: refresh

                anchors.right: parent.right
                anchors.verticalCenter: parent.verticalCenter
                icon: "refresh"
                onClicked: Daemon.command("github", "refresh", [])
            }
        }

        // The last two, by title.
        Repeater {
            model: root.unread.slice(0, 2)

            Row {
                id: line

                required property var modelData

                width: column.width
                spacing: Theme.spaceSmall

                Symbol {
                    id: icon

                    anchors.verticalCenter: parent.verticalCenter
                    name: line.modelData.icon
                    size: Theme.textTitle
                    color: Theme.muted
                }

                Text {
                    anchors.verticalCenter: parent.verticalCenter
                    width: parent.width - icon.width - parent.spacing
                    text: line.modelData.title
                    textFormat: Text.PlainText
                    elide: Text.ElideRight
                    maximumLineCount: 1
                    color: Theme.foreground
                    font.pixelSize: Theme.textCaption
                    font.family: Theme.fontFamily
                }
            }
        }
    }
}
