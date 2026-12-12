if functions -q fish_prompt
    functions --copy fish_prompt __phub_original_prompt
    function fish_prompt
        set -l prompt (__phub_original_prompt | string collect --no-trim-newlines)
        if not set -q NO_COLOR
            set_color --bold cyan
        end
        printf '[phub:%s]' "$PHUB_PROJECT"
        set_color normal
        printf ' %s' "$prompt"
    end
end

complete -c phub -f
complete -c phub -n __fish_use_subcommand -a 'sudo help'
complete -c phub -n __fish_use_subcommand -l help
if test "$PHUB_SHELL_MODE" = dashboard
    function exit
        if not set -q argv[1]
            set argv 0
        end
        builtin exit $argv
    end

    complete -c phub -n __fish_use_subcommand -a 'list switch shell tui close stop'
    complete -c phub -n '__fish_is_nth_token 2; and __fish_seen_subcommand_from switch shell' \
        -a '(string split \n -- "$PHUB_PROJECTS")'
end
