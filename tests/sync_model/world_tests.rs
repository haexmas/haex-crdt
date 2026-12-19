use std::collections::HashSet;

use super::missing_clear_conflicts;

#[test]
fn each_clear_requires_its_own_displaced_claim() {
    let cleared = HashSet::from([
        ("{\"id\":\"x\"}".to_string(), "20/0".to_string()),
        ("{\"id\":\"x\"}".to_string(), "40/0".to_string()),
    ]);
    let only_first_claim = vec![(
        "{\"id\":\"x\"}".to_string(),
        "slug".to_string(),
        "10/0".to_string(),
    )];

    assert_eq!(
        missing_clear_conflicts(&cleared, &only_first_claim).len(),
        1
    );
}
