// A sample Quickshell config, which the test VM runs at startup. Edit it here, then press
// Ctrl+Alt+Backspace in the VM to restart custco and Quickshell with it.

import QtQuick
import QtQuick.Layouts
import Quickshell
import Quickshell.Io
import Quickshell.Wayland

ShellRoot {
    // A bar along the top of every screen. It reserves its space, so windows open below it.
    Variants {
        model: Quickshell.screens

        PanelWindow {
            required property var modelData

            screen: modelData
            anchors {
                top: true
                left: true
                right: true
            }
            implicitHeight: 32
            color: "#1e2430"

            RowLayout {
                anchors.fill: parent
                anchors.leftMargin: 12
                anchors.rightMargin: 12
                spacing: 12

                Text {
                    text: "custco"
                    color: "#9fb4d8"
                    font.bold: true
                    font.pixelSize: 14
                }

                Rectangle {
                    implicitWidth: label.implicitWidth + 16
                    implicitHeight: 22
                    radius: 4
                    color: button.containsMouse ? "#3b4a6b" : "#2c3444"

                    Text {
                        id: label
                        anchors.centerIn: parent
                        text: "Terminal"
                        color: "#f2f4f8"
                        font.pixelSize: 13
                    }

                    MouseArea {
                        id: button
                        anchors.fill: parent
                        hoverEnabled: true
                        onClicked: terminal.startDetached()
                    }
                }

                // The open windows, whichever layout each is in, with the focused one lit up.
                // A click goes to a window and a middle click closes it. custco tells
                // Quickshell about them through wlr-foreign-toplevel-management.
                Repeater {
                    model: ToplevelManager.toplevels

                    Rectangle {
                        id: task
                        required property var modelData

                        Layout.maximumWidth: 180
                        implicitWidth: taskLabel.implicitWidth + 16
                        implicitHeight: 22
                        radius: 4
                        color: task.modelData.activated ? "#4c6396" : taskArea.containsMouse ? "#3b4a6b" : "#2c3444"

                        Text {
                            id: taskLabel
                            anchors.fill: parent
                            anchors.leftMargin: 8
                            anchors.rightMargin: 8
                            verticalAlignment: Text.AlignVCenter
                            elide: Text.ElideRight
                            text: task.modelData.title || task.modelData.appId
                            color: "#f2f4f8"
                            font.pixelSize: 13
                        }

                        MouseArea {
                            id: taskArea
                            anchors.fill: parent
                            hoverEnabled: true
                            acceptedButtons: Qt.LeftButton | Qt.MiddleButton
                            onClicked: event => {
                                if (event.button === Qt.MiddleButton)
                                    task.modelData.close();
                                else
                                    task.modelData.activate();
                            }
                        }
                    }
                }

                Item {
                    Layout.fillWidth: true
                }

                Text {
                    text: Qt.formatDateTime(clock.date, "ddd d MMM  hh:mm:ss")
                    color: "#f2f4f8"
                    font.pixelSize: 13
                }
            }
        }
    }

    SystemClock {
        id: clock
        precision: SystemClock.Seconds
    }

    Process {
        id: terminal
        command: ["ghostty", "--gtk-single-instance=false"]
    }
}
