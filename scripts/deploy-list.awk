function advance() {
    do ch = substr(input, ++pos, 1)
    while (ch ~ /[ \t\r\n]/)
}

function string(    start, c, hex) {
    if (ch != "\"") exit 1
    start = pos
    while ((c = substr(input, ++pos, 1)) != "\"") {
        if (c == "" || c < " ") exit 1
        if (c == "\\") {
            c = substr(input, ++pos, 1)
            if (c == "u") {
                hex = substr(input, pos+1, 4)
                if (length(hex) != 4 || hex ~ /[^0-9a-fA-F]/) exit 1
                pos += 4
            } else if (c !~ /^["\\\/bfnrt]$/) exit 1
        }
    }
    c = substr(input, start, pos-start+1)
    advance()
    return c
}

function value(path, depth,    token, endchar, key, child, seen, start) {
    if (depth > 128) exit 1
    token = ch
    if (ch == "{" || ch == "[") {
        endchar = ch == "{" ? "}" : "]"
        advance()
        if (ch != endchar) {
            do {
                if (token == "{") {
                    key = string()
                    if (index(key, "\\") || seen[key]++ || ch != ":") exit 1
                    advance()
                    child = path SUBSEP substr(key, 2, length(key)-2)
                } else child = path SUBSEP "[]"
                value(child, depth+1)
                if (ch != ",") break
                advance()
            } while (1)
        }
        if (ch != endchar) exit 1
        advance()
    } else if (ch == "\"") token = string()
    else {
        start = pos
        while (ch ~ /[a-z0-9.E+-]/) ch = substr(input, ++pos, 1)
        token = substr(input, start, pos-start)
        if (token !~ /^(true|false|null|-?(0|[1-9][0-9]*)(\.[0-9]+)?([eE][+-]?[0-9]+)?)$/) exit 1
        pos--
        advance()
    }

    if (depth == 1) envelope[substr(path, 2)] = token
    if (path == list && token == "[") listed = 1
    if (path == row SUBSEP "id") id = token
    if (path == row SUBSEP "phase") phase = token
    if (path == row SUBSEP "activity") activity = token
    if (path == row) {
        if (token != "{" || id !~ /^".+"$/) exit 1
        if (kind == "lane" && (phase !~ /^".+"$/ || activity !~ /^".+"$/)) exit 1
        if (kind == "move" || (phase == "\"live\"" && activity !~ /^"(idle|shell|stopped|done|failed)"$/)) print id
        id = phase = activity = ""
    }
}

{ input = input $0 "\n" }
END {
    list = SUBSEP "data" SUBSEP (kind == "move" ? "moves" : "units")
    row = list SUBSEP "[]"
    advance()
    value("", 0)
    if (ch != "" || !listed || envelope["schema"] != "\"airship/v1\"" ||
        envelope["ok"] != "true" || envelope["host"] !~ /^".+"$/ ||
        envelope["command"] != "\"" kind " ls\"" ||
        envelope["warnings"] != "[" || ("error" in envelope)) exit 1
}
