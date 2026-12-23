import QtQuick
import qs.island

// One line of news over its title: a failed run, a pull request, or what
// several of them add up to. A click opens it, which the plugin does.
Item {
    id: root

    property var payload: ({})
    readonly property color tint: payload.tone === "danger" ? Theme.danger : payload.tone === "success" ? Theme.success : Theme.accent
    // The island follows the text, up to this wide.
    readonly property real widest: 380

    implicitWidth: icon.width + Theme.spaceMedium + words.width + Theme.padding * 2
    implicitHeight: words.implicitHeight + Theme.spaceMedium * 2

    Symbol {
        id: icon

        x: Theme.padding
        anchors.verticalCenter: parent.verticalCenter
        name: root.payload.icon ?? "notifications"
        size: Theme.textHeadline
        color: root.tint
    }

    Column {
        id: words

        x: icon.x + icon.width + Theme.spaceMedium
        anchors.verticalCenter: parent.verticalCenter
        width: Math.min(root.widest, Math.max(label.implicitWidth, title.implicitWidth))
        spacing: 2

        Text {
            id: label

            width: parent.width
            text: [root.payload.label, root.payload.repo].filter(part => part).join(" · ")
            textFormat: Text.PlainText
            elide: Text.ElideRight
            color: Theme.muted
            font.pixelSize: Theme.textCaption
            font.family: Theme.fontFamily
            font.weight: Theme.weightLabel
        }

        Text {
            id: title

            width: parent.width
            text: root.payload.title ?? ""
            textFormat: Text.PlainText
            wrapMode: Text.Wrap
            maximumLineCount: 2
            elide: Text.ElideRight
            color: Theme.foreground
            font.pixelSize: Theme.textBody
            font.family: Theme.fontFamily
            font.weight: Theme.weightTitle
        }
    }
}
