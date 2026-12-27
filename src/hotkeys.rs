//! Layout-independent explicit control shortcuts. Plain pasted letters and
//! spaces must never grant authorization.
use crossterm::event::{KeyCode,KeyEvent,KeyEventKind,KeyModifiers};
pub fn cancel_key(k:KeyEvent)->bool{
    k.kind!=KeyEventKind::Release && (k.code==KeyCode::Char('\u{3}') ||
        (k.modifiers.contains(KeyModifiers::CONTROL) && matches!(k.code,KeyCode::Char('c'|'C'|'с'|'С'))))
}
pub fn permission_key(k:KeyEvent)->bool{
    k.modifiers==KeyModifiers::CONTROL && matches!(k.code,KeyCode::Char('y'|'Y'|'н'|'Н'))
}
#[cfg(test)]
mod tests{
    use super::*;
    fn k(c:char,m:KeyModifiers)->KeyEvent{KeyEvent::new(KeyCode::Char(c),m)}
    #[test]fn russian_shortcuts_and_etx(){
        for c in ['c','C','с','С']{assert!(cancel_key(k(c,KeyModifiers::CONTROL)));assert!(!cancel_key(k(c,KeyModifiers::NONE)));}
        assert!(cancel_key(k('\u{3}',KeyModifiers::NONE)));
        assert!(!cancel_key(KeyEvent::new_with_kind(KeyCode::Char('с'),KeyModifiers::CONTROL,KeyEventKind::Release)));
        for c in ['y','Y','н','Н']{assert!(permission_key(k(c,KeyModifiers::CONTROL)));assert!(!permission_key(k(c,KeyModifiers::NONE)));assert!(!permission_key(k(c,KeyModifiers::CONTROL|KeyModifiers::ALT)));}
        assert!(!permission_key(k('\u{19}',KeyModifiers::NONE)));
    }
}
