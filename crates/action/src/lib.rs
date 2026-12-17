use pylon_kernel::{AppManifest, ManifestAction, ManifestField};

// ---------------------------------------------------------------------------
// Action descriptor — runtime-facing action metadata
// ---------------------------------------------------------------------------

/// An action descriptor holds the contract for a single named action.
/// It describes what inputs the action accepts, derived from the manifest.
/// It does not implement execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionDescriptor {
    pub name: String,
    pub input: Vec<InputField>,
}

/// An input field descriptor for an action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputField {
    pub name: String,
    pub field_type: String,
    pub optional: bool,
}

impl InputField {
    pub fn from_manifest_field(f: &ManifestField) -> Self {
        Self {
            name: f.name.clone(),
            field_type: f.field_type.clone(),
            optional: f.optional,
        }
    }
}

impl ActionDescriptor {
    pub fn from_manifest(ma: &ManifestAction) -> Self {
        Self {
            name: ma.name.clone(),
            input: ma
                .input
                .iter()
                .map(InputField::from_manifest_field)
                .collect(),
        }
    }
}

// ---------------------------------------------------------------------------
// Action registry — all actions from a manifest
// ---------------------------------------------------------------------------

/// A registry of action descriptors, built from a manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionRegistry {
    pub actions: Vec<ActionDescriptor>,
}

impl ActionRegistry {
    pub fn from_manifest(manifest: &AppManifest) -> Self {
        Self {
            actions: manifest
                .actions
                .iter()
                .map(ActionDescriptor::from_manifest)
                .collect(),
        }
    }

    pub fn get(&self, name: &str) -> Option<&ActionDescriptor> {
        self.actions.iter().find(|a| a.name == name)
    }

    pub fn names(&self) -> Vec<&str> {
        self.actions.iter().map(|a| a.name.as_str()).collect()
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use pylon_kernel::ManifestField;

    // Synthesizes a manifest with two actions in memory rather than
    // reading from an example app, whose shape evolves independently and
    // would make these assertions fragile. The shape mirrors what the
    // SDK's buildManifest emits, so it still exercises the real
    // ActionRegistry::from_manifest path.
    fn test_manifest() -> AppManifest {
        AppManifest {
            required_env: Vec::new(),
            build: Default::default(),
            shards: Vec::new(),
            services: Vec::new(),
            offline: None,
            manifest_version: 1,
            name: "test".into(),
            version: "0.0.0".into(),
            entities: vec![],
            routes: vec![],
            queries: vec![],
            policies: vec![],
            actions: vec![
                ManifestAction {
                    name: "createTodo".into(),
                    input: vec![
                        ManifestField {
                            name: "title".into(),
                            field_type: "string".into(),
                            optional: false,
                            unique: false,
                            crdt: None,
                            server_only: false,
                            readonly: false,
                            default: None,
                            enum_values: None,
                            encrypted: false,
                            sync_omit: false,
                            max_length: None,
                            unsearchable: false,
                            nullable: false,
                        },
                        ManifestField {
                            name: "authorId".into(),
                            field_type: "id(User)".into(),
                            optional: false,
                            unique: false,
                            crdt: None,
                            server_only: false,
                            readonly: false,
                            default: None,
                            enum_values: None,
                            encrypted: false,
                            sync_omit: false,
                            max_length: None,
                            unsearchable: false,
                            nullable: false,
                        },
                    ],
                    ..Default::default()
                },
                ManifestAction {
                    name: "toggleTodo".into(),
                    input: vec![ManifestField {
                        name: "id".into(),
                        field_type: "id(Todo)".into(),
                        optional: false,
                        unique: false,
                        crdt: None,
                        server_only: false,
                        readonly: false,
                        default: None,
                        enum_values: None,
                        encrypted: false,
                        sync_omit: false,
                        max_length: None,
                        unsearchable: false,
                        nullable: false,
                    }],
                    ..Default::default()
                },
            ],
            auth: Default::default(),
            llm: Default::default(),
            connections: vec![],
            crons: vec![],
            fonts: vec![],
        }
    }

    #[test]
    fn registry_from_manifest() {
        let reg = ActionRegistry::from_manifest(&test_manifest());
        assert_eq!(reg.actions.len(), 2);
        assert_eq!(reg.names(), vec!["createTodo", "toggleTodo"]);
    }

    #[test]
    fn get_action_by_name() {
        let reg = ActionRegistry::from_manifest(&test_manifest());
        let a = reg.get("createTodo").unwrap();
        assert_eq!(a.name, "createTodo");
        assert_eq!(a.input.len(), 2);
        assert_eq!(a.input[0].name, "title");
        assert_eq!(a.input[0].field_type, "string");
        assert_eq!(a.input[1].name, "authorId");
        assert_eq!(a.input[1].field_type, "id(User)");
    }

    #[test]
    fn get_missing_action_returns_none() {
        let reg = ActionRegistry::from_manifest(&test_manifest());
        assert!(reg.get("nonexistent").is_none());
    }

    #[test]
    fn descriptor_from_manifest_action() {
        let ma = ManifestAction {
            name: "doThing".into(),
            input: vec![
                ManifestField {
                    name: "x".into(),
                    field_type: "string".into(),
                    optional: false,
                    unique: false,
                    crdt: None,
                    server_only: false,
                    readonly: false,
                    default: None,
                    enum_values: None,
                    encrypted: false,
                    sync_omit: false,
                    max_length: None,
                    unsearchable: false,
                    nullable: false,
                },
                ManifestField {
                    name: "y".into(),
                    field_type: "int".into(),
                    optional: true,
                    unique: false,
                    crdt: None,
                    server_only: false,
                    readonly: false,
                    default: None,
                    enum_values: None,
                    encrypted: false,
                    sync_omit: false,
                    max_length: None,
                    unsearchable: false,
                    nullable: false,
                },
            ],
            ..Default::default()
        };
        let desc = ActionDescriptor::from_manifest(&ma);
        assert_eq!(desc.name, "doThing");
        assert_eq!(desc.input.len(), 2);
        assert!(!desc.input[0].optional);
        assert!(desc.input[1].optional);
    }
}
