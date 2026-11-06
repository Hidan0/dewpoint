-- You must enable the exrc setting in neovim for this config file to be used.
local rust_analyzer = {
    cargo = {
        target = "riscv32imc-unknown-none-elf",
        allTargets = false,
    },
}

-- Note the rustaceanvim name of the language server is rust-analyzer with a dash.
vim.lsp.config("rust-analyzer", {
    settings = {
        ["rust-analyzer"] = rust_analyzer,
    },
})
