# Picks what to share, for xdg-desktop-portal-wlr: reads the screens and windows on offer, one
# to a line, shows them in fuzzel, and prints the line that was picked.
#
# A window's line ends with its identifier in custco's window list, 32 random characters in
# brackets, which is how xdg-desktop-portal-wlr tells apart windows with the same title. The
# lines are shown without it, and the line picked is found again by its place in the list.

offered=$(cat)
shown=$(printf '%s\n' "$offered" | sed -E 's/^(Window: .*) \([[:alnum:]]{32}\)$/\1/')
index=$(printf '%s\n' "$shown" | fuzzel --dmenu --index --only-match --prompt 'Share: ') || exit 0
# Nothing printed means nothing is shared.
case $index in
'' | *[!0-9]*) exit 0 ;;
esac
printf '%s\n' "$offered" | sed -n "$((index + 1))p"
