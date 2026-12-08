#!/usr/bin/env bash
# Sourced by the release scripts. compare_versions A B prints 1, 0 or -1 as A is newer than, the same as or older
# than B, by semver precedence. Both must be MAJOR.MINOR.PATCH with an optional prerelease suffix.

# Compares two numeric identifiers of any length. Semver forbids leading zeros, so the longer one is bigger.
compare_numbers() {
    if ((${#1} != ${#2})); then
        ((${#1} > ${#2})) && echo 1 || echo -1
    elif [[ $1 == "$2" ]]; then
        echo 0
    else
        [[ $1 > $2 ]] && echo 1 || echo -1
    fi
}

compare_versions() {
    local a_core=${1%%-*} b_core=${2%%-*} a_pre='' b_pre='' i result
    [[ $1 == *-* ]] && a_pre=${1#*-}
    [[ $2 == *-* ]] && b_pre=${2#*-}

    local -a a_parts b_parts
    IFS=. read -ra a_parts <<<"$a_core"
    IFS=. read -ra b_parts <<<"$b_core"
    for i in 0 1 2; do
        result=$(compare_numbers "${a_parts[i]}" "${b_parts[i]}")
        if ((result != 0)); then
            echo "$result"
            return
        fi
    done

    # A version without a prerelease suffix is newer than any prerelease of it.
    if [[ -z $a_pre || -z $b_pre ]]; then
        if [[ -z $a_pre && -z $b_pre ]]; then
            echo 0
        elif [[ -z $a_pre ]]; then
            echo 1
        else
            echo -1
        fi
        return
    fi

    IFS=. read -ra a_parts <<<"$a_pre"
    IFS=. read -ra b_parts <<<"$b_pre"
    for ((i = 0; i < ${#a_parts[@]} && i < ${#b_parts[@]}; i++)); do
        local a=${a_parts[i]} b=${b_parts[i]}
        if [[ $a =~ ^[0-9]+$ && $b =~ ^[0-9]+$ ]]; then
            result=$(compare_numbers "$a" "$b")
        elif [[ $a =~ ^[0-9]+$ ]]; then
            result=-1
        elif [[ $b =~ ^[0-9]+$ ]]; then
            result=1
        elif [[ $a == "$b" ]]; then
            result=0
        elif [[ $a > $b ]]; then
            result=1
        else
            result=-1
        fi
        if ((result != 0)); then
            echo "$result"
            return
        fi
    done
    if ((${#a_parts[@]} == ${#b_parts[@]})); then
        echo 0
    elif ((${#a_parts[@]} > ${#b_parts[@]})); then
        echo 1
    else
        echo -1
    fi
}
