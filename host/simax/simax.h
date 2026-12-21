// x86Sim: what simax's files (one dylib: simax.m and the simax_*.m beside it) call in each other. Included after UIKit.
#ifndef X86SIM_SIMAX_H
#define X86SIM_SIMAX_H

// simax.m
void simax_log(const char* fmt, ...);   // X86SIM_AX_LOG: to the process's stderr
id simax_find_oid(NSString* oid);
UIResponder* simax_first_responder(void);
NSString* simax_hex(id o);
// simax_engines.m, simax_unity.m
void simax_engines_screen_reader(void);
int simax_engine_view(UIView* v);
NSArray* simax_engine_elements(UIView* v);
NSArray* simax_unity_elements(UIView* v);
NSDictionary* simax_unity_type(NSDictionary* req);
NSDictionary* simax_unity_activate(NSString* oid);
// simax_pixels.m, simax_lists.m
NSString* simax_pixel_kind(UIView* v);
void simax_pixels_note(NSMutableArray* out, UIView* v, CGRect f, int win, CGRect screen);
BOOL simax_list_without_cells(UIView* v);
// simax_actions.m, simax_controls.m
BOOL simax_actions_handle(NSString* op, NSDictionary* req, void (^reply)(NSDictionary*));
BOOL simax_controls_handle(NSString* op, NSDictionary* req, void (^reply)(NSDictionary*));

// the request handlers' readers of a view's properties (simax_actions.m, simax_controls.m; unused elsewhere)
static __attribute__((unused)) BOOL isa_(id o, NSString* cls) {
	Class c = NSClassFromString(cls);
	return c && [o isKindOfClass:c];
}

static __attribute__((unused)) NSString* s_(id v) {
	if (!v) return nil;
	if ([v isKindOfClass:[NSString class]]) return [(NSString*)v length] ? v : nil;
	if ([v isKindOfClass:[NSAttributedString class]]) { NSString* s = [v string]; return s.length ? s : nil; }
	if ([v respondsToSelector:@selector(stringValue)]) return [v stringValue];
	return nil;
}

static __attribute__((unused)) id kv(id o, NSString* k) {
	@try { return [o valueForKey:k]; } @catch (id ex) { return nil; }
}

static __attribute__((unused)) NSArray* rect_a(CGRect f) {
	return @[ @(round(f.origin.x * 10) / 10), @(round(f.origin.y * 10) / 10), @(round(f.size.width * 10) / 10), @(round(f.size.height * 10) / 10) ];
}

#endif
