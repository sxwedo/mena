use std::fs;

use anyhow::Result;
use tempfile::tempdir;

use super::*;
use super::{DiscoveredProvider, DiscoveredScope, parse_frontmatter, scan_skill_root};

#[test]
fn catalog_scans_and_filters() -> Result<()> {
    let dir = tempdir()?;
    let claude_skills = dir.path().join(".claude").join("skills");
    fs::create_dir_all(&claude_skills)?;

    let test_skill = claude_skills.join("test-skill.md");
    fs::write(
        &test_skill,
        "---\ndescription: \"A test skill\"\ntriggers: test\n---\nBody",
    )?;

    let catalog = SkillCatalog::scan(Some(dir.path()), None)?;
    assert_eq!(catalog.skills().len(), 1);
    assert_eq!(catalog.skills()[0].name, "test-skill");
    assert_eq!(
        catalog.skills()[0].description.as_deref(),
        Some("A test skill")
    );

    let filtered = catalog.filter(Some("claude"), Some("global"))?;
    assert_eq!(filtered.len(), 1);

    let non_matching = catalog.filter(Some("codex"), None)?;
    assert_eq!(non_matching.len(), 0);

    let detail = catalog.inspect("test-skill", None, None)?;
    assert_eq!(detail.skill.name, "test-skill");
    assert!(detail.content.contains("Body"));

    Ok(())
}

#[test]
fn inspect_rejects_ambiguous_names_until_filters_make_them_unique() -> Result<()> {
    let home = tempdir()?;
    let workspace = tempdir()?;
    let global = home.path().join(".claude/skills/shared");
    let local = workspace.path().join(".codex/skills/shared");
    fs::create_dir_all(&global)?;
    fs::create_dir_all(&local)?;
    fs::write(global.join("SKILL.md"), "# Global")?;
    fs::write(local.join("SKILL.md"), "# Workspace")?;

    let catalog = SkillCatalog::scan(Some(home.path()), Some(workspace.path()))?;
    let error = catalog
        .inspect("shared", None, None)
        .expect_err("unqualified duplicate name must be ambiguous");
    assert!(format!("{error:#}").contains("--provider"));

    let detail = catalog.inspect("shared", Some("codex"), Some("workspace"))?;
    assert!(detail.content.contains("Workspace"));
    Ok(())
}

#[test]
fn rejects_unknown_filters() -> Result<()> {
    let catalog = SkillCatalog::scan(None, None)?;
    let error = catalog
        .filter(Some("unknown"), None)
        .expect_err("unknown provider must be rejected");
    assert!(format!("{error:#}").contains("unsupported skill provider"));
    Ok(())
}

#[test]
fn scans_skill_directories() -> Result<()> {
    let dir = tempdir()?;
    let claude_skills = dir.path().join(".claude").join("skills");
    fs::create_dir_all(&claude_skills)?;

    let ponytail_dir = claude_skills.join("ponytail");
    fs::create_dir_all(&ponytail_dir)?;
    fs::write(ponytail_dir.join("SKILL.md"), "---\nname: ponytail\n---")?;

    let direct_skill = claude_skills.join("git-flow.md");
    fs::write(direct_skill, "# Git Flow")?;

    let mut discovered = Vec::new();
    scan_skill_root(
        &claude_skills,
        DiscoveredProvider::Claude,
        DiscoveredScope::Global,
        None,
        &mut discovered,
    )?;

    assert_eq!(discovered.len(), 2);
    let names: Vec<_> = discovered.iter().map(|s| s.name.as_str()).collect();
    assert!(names.contains(&"ponytail"));
    assert!(names.contains(&"git-flow"));
    Ok(())
}

#[test]
fn parses_multiline_yaml_frontmatter() {
    let text = "---\nname: ponytail\ndescription: >\n  Forces the laziest solution that actually works, simplest, shortest, most\n  minimal. Channels a senior dev who has seen everything...\ntriggers: ponytail, lazy, yagni\n---\n# Content";
    let fm = parse_frontmatter(text);
    assert_eq!(fm.name.as_deref(), Some("ponytail"));
    assert!(
        fm.description
            .as_ref()
            .unwrap()
            .contains("Forces the laziest solution")
    );
    assert!(
        fm.description
            .as_ref()
            .unwrap()
            .contains("Channels a senior dev")
    );
}

#[test]
fn parses_frontmatter_correctly() {
    let text = r#"---
name: ponytail
description: "Forces the laziest solution that actually works"
triggers: ponytail, lazy, yagni
---
# Skill title
Body text here...
"#;
    let fm = parse_frontmatter(text);
    assert_eq!(fm.name.as_deref(), Some("ponytail"));
    assert_eq!(
        fm.description.as_deref(),
        Some("Forces the laziest solution that actually works")
    );
    assert_eq!(fm.triggers, vec!["ponytail", "lazy", "yagni"]);
}

#[test]
fn falls_back_to_first_prose_line() {
    let text = "# My Skill\n\nThis is a cool skill description.\n\nMore details.";
    let fm = parse_frontmatter(text);
    assert_eq!(
        fm.description.as_deref(),
        Some("This is a cool skill description.")
    );
}

#[test]
fn fallback_ignores_frontmatter_fields() {
    let fm = parse_frontmatter("---\nname: compact\n---\n# Compact\n\nBody description.");
    assert_eq!(fm.name.as_deref(), Some("compact"));
    assert_eq!(fm.description.as_deref(), Some("Body description."));
}

#[test]
fn parses_trigger_lists_without_yaml_markers() {
    let fm = parse_frontmatter("---\ntriggers:\n  - review\n  - refactor\n---\nBody");
    assert_eq!(fm.triggers, ["review", "refactor"]);
}
