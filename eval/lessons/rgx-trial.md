# Lessons distilled from the Copilot reviews/advice in the 2026-11-09 cloud trials
# (sources: rgx-pipfile, rgx-nofiles, rgx-mmap). Judge them on the other 17 rgx tasks only.

- File type globs live in crates/ignore/src/default_types.rs: add the glob to the existing type's list (for example toml or tf), never create a new type, and keep the entries sorted. (from: Thêm Pipfile vào loại file toml mặc định của ripgrep)
- User-facing warning and message strings in Rust are often split over several lines with a trailing backslash; edit only the first line of the string literal and copy it exactly from read_file. (from: Dịch câu mở đầu của cảnh báo khi không có file nào được tìm kiếm)
- Defaults chosen from flags (memory maps, threads, sorting) are decided in crates/core/flags/hiargs.rs, not in the searcher crate; search there for the number you need to change. (from: Nâng số file tối đa khi ripgrep tự dùng memory map)
