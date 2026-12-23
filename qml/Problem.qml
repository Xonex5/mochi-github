import QtQuick
import qs.island

// What keeps the plugin from reading GitHub, and how to fix it.
Item {
    id: root

    property var problem: null

    implicitHeight: words.implicitHeight

    Symbol {
        id: icon

        anchors.verticalCenter: parent.verticalCenter
        name: root.problem?.icon ?? "cloud_off"
        size: Theme.textHeadline
        color: Theme.muted
    }

    Column {
        id: words

        anchors.left: icon.right
        anchors.leftMargin: Theme.spaceMedium
        anchors.right: parent.right
        spacing: 2

        Text {
            width: parent.width
            text: root.problem?.text ?? ""
            textFormat: Text.PlainText
            wrapMode: Text.Wrap
            color: Theme.foreground
            font.pixelSize: Theme.textBody
            font.family: Theme.fontFamily
            font.weight: Theme.weightLabel
        }

        Text {
            width: parent.width
            text: root.problem?.fix ?? ""
            textFormat: Text.PlainText
            wrapMode: Text.Wrap
            color: Theme.muted
            font.pixelSize: Theme.textCaption
            font.family: Theme.fontFamily
        }
    }
}
