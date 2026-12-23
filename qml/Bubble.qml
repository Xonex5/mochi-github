import QtQuick
import qs.island

// The unread count next to the island, with a red mark while a
// repository's CI fails.
Item {
    id: root

    property var payload: ({})
    readonly property int failing: payload.failing ?? 0
    readonly property string count: `${payload.count ?? 0}${payload.more ? "+" : ""}`
    readonly property string tooltip: {
        const unread = `${count} unread on GitHub`;
        if (failing === 0)
            return unread;
        return `${unread}, CI fails in ${failing === 1 ? "1 repository" : `${failing} repositories`}`;
    }

    implicitWidth: row.implicitWidth + Theme.spaceMedium
    implicitHeight: 26

    Row {
        id: row

        anchors.centerIn: parent
        spacing: Theme.spaceTiny

        Item {
            anchors.verticalCenter: parent.verticalCenter
            width: icon.width
            height: icon.height

            Symbol {
                id: icon

                name: "fork_right"
                size: Theme.textTitle
                color: Theme.foreground
            }

            Rectangle {
                visible: root.failing > 0
                anchors.right: parent.right
                anchors.top: parent.top
                anchors.rightMargin: -2
                width: 7
                height: 7
                radius: height / 2
                color: Theme.danger
            }
        }

        Text {
            anchors.verticalCenter: parent.verticalCenter
            text: root.count
            textFormat: Text.PlainText
            color: Theme.foreground
            font.pixelSize: Theme.textCaption
            font.family: Theme.fontFamily
            font.weight: Theme.weightTitle
            font.features: {
                "tnum": 1
            }
        }
    }
}
