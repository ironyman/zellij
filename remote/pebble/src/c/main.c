// Zellij Remote for Pebble: the AI tasks and Claude sessions of a paired Zellij host, and the
// usual things to do with them from the wrist - run a task now, snooze or unschedule it, answer a
// Claude permission prompt, or dictate a message to an agent.
//
// The phone side (src/pkjs/index.js) talks to the signaling server and sends what to show over
// AppMessage, one item per message:
//
//   phone -> watch  Cmd=CMD_STATUS  Status: what the connection is doing ("" when all is well)
//                   Cmd=CMD_BEGIN   Count: how many items follow
//                   Cmd=CMD_ITEM    Index, Id, Kind, Title, Subtitle, State
//                   Cmd=CMD_NOTIFY  Title, Text: something happened (vibrates)
//                   Cmd=CMD_RESULT  Text: how an action went
//   watch -> phone  Cmd=CMD_REFRESH
//                   Cmd=CMD_ACTION  Id, Kind, Action, Text (a dictated message)

#include <pebble.h>

enum {
  CMD_STATUS = 1,
  CMD_BEGIN = 2,
  CMD_ITEM = 3,
  CMD_NOTIFY = 4,
  CMD_RESULT = 5,
  CMD_REFRESH = 10,
  CMD_ACTION = 11,
};

enum { KIND_TASK = 0, KIND_SESSION = 1 };

// as index.js numbers them
enum {
  STATE_NOT_STARTED = 0,
  STATE_SCHEDULED = 1,
  STATE_MISSED = 2,
  STATE_WAITING_USAGE = 3,
  STATE_RUNNING = 4,
  STATE_DONE = 5,
  STATE_ENDED = 6,
  STATE_NEEDS_INPUT = 7,
  STATE_WORKING = 8,
};

typedef enum {
  ACTION_RUN_NOW = 1,
  ACTION_MESSAGE = 2,
  ACTION_SNOOZE = 3,
  ACTION_UNSCHEDULE = 4,
  ACTION_YES = 5,
  ACTION_YES_ALWAYS = 6,
  ACTION_NO = 7,
  ACTION_CONTINUE = 8,
} Action;

#define MAX_ITEMS 24
#define ID_LENGTH 40
#define TITLE_LENGTH 64
#define SUBTITLE_LENGTH 48
#define STATUS_LENGTH 48

typedef struct {
  char id[ID_LENGTH];
  char title[TITLE_LENGTH];
  char subtitle[SUBTITLE_LENGTH];
  int kind;
  int state;
} Item;

static Item s_items[MAX_ITEMS];
static int s_count;
static char s_status[STATUS_LENGTH] = "Connecting...";

static Window *s_main_window;
static MenuLayer *s_menu;

// the item the action menu is for (copied: the list may change meanwhile)
static Item s_selected;
static Window *s_action_window;
static MenuLayer *s_action_menu;
#define MAX_ACTIONS 6
static Action s_actions[MAX_ACTIONS];
static int s_action_count;

static Window *s_notice_window;
static TextLayer *s_notice_title;
static TextLayer *s_notice_body;
static AppTimer *s_notice_timer;
static char s_notice_title_text[TITLE_LENGTH];
static char s_notice_body_text[160];

#if defined(PBL_MICROPHONE)
static DictationSession *s_dictation;
#endif

// Talking to the phone

static void send_command(int cmd, const Item *item, Action action, const char *text) {
  DictionaryIterator *out;
  if (app_message_outbox_begin(&out) != APP_MSG_OK) {
    return;
  }
  dict_write_int32(out, MESSAGE_KEY_Cmd, cmd);
  if (item) {
    dict_write_cstring(out, MESSAGE_KEY_Id, item->id);
    dict_write_int32(out, MESSAGE_KEY_Kind, item->kind);
    dict_write_int32(out, MESSAGE_KEY_Action, action);
  }
  if (text) {
    dict_write_cstring(out, MESSAGE_KEY_Text, text);
  }
  app_message_outbox_send();
}

static void copy_string(char *to, size_t size, Tuple *tuple) {
  if (tuple && tuple->type == TUPLE_CSTRING) {
    strncpy(to, tuple->value->cstring, size - 1);
    to[size - 1] = '\0';
  } else {
    to[0] = '\0';
  }
}

static int tuple_int(Tuple *tuple, int fallback) {
  return tuple ? (int)tuple->value->int32 : fallback;
}

static void show_notice(const char *title, const char *body);

static void inbox_received(DictionaryIterator *iter, void *context) {
  int cmd = tuple_int(dict_find(iter, MESSAGE_KEY_Cmd), 0);
  switch (cmd) {
    case CMD_STATUS:
      copy_string(s_status, sizeof(s_status), dict_find(iter, MESSAGE_KEY_Status));
      break;
    case CMD_BEGIN:
      s_count = tuple_int(dict_find(iter, MESSAGE_KEY_Count), 0);
      if (s_count > MAX_ITEMS) {
        s_count = MAX_ITEMS;
      }
      for (int i = 0; i < s_count; i++) {
        s_items[i].title[0] = '\0';
        s_items[i].id[0] = '\0';
      }
      break;
    case CMD_ITEM: {
      int index = tuple_int(dict_find(iter, MESSAGE_KEY_Index), -1);
      if (index < 0 || index >= s_count) {
        return;
      }
      Item *item = &s_items[index];
      copy_string(item->id, sizeof(item->id), dict_find(iter, MESSAGE_KEY_Id));
      copy_string(item->title, sizeof(item->title), dict_find(iter, MESSAGE_KEY_Title));
      copy_string(item->subtitle, sizeof(item->subtitle), dict_find(iter, MESSAGE_KEY_Subtitle));
      item->kind = tuple_int(dict_find(iter, MESSAGE_KEY_Kind), KIND_TASK);
      item->state = tuple_int(dict_find(iter, MESSAGE_KEY_State), STATE_NOT_STARTED);
      break;
    }
    case CMD_NOTIFY: {
      char title[TITLE_LENGTH], body[160];
      copy_string(title, sizeof(title), dict_find(iter, MESSAGE_KEY_Title));
      copy_string(body, sizeof(body), dict_find(iter, MESSAGE_KEY_Text));
      vibes_double_pulse();
      show_notice(title, body);
      return;
    }
    case CMD_RESULT: {
      char text[160];
      copy_string(text, sizeof(text), dict_find(iter, MESSAGE_KEY_Text));
      show_notice("Zellij", text);
      return;
    }
    default:
      return;
  }
  if (s_menu) {
    menu_layer_reload_data(s_menu);
  }
}

// The notice: what happened, for a few seconds

static void notice_timeout(void *data) {
  s_notice_timer = NULL;
  if (s_notice_window && window_stack_contains_window(s_notice_window)) {
    window_stack_remove(s_notice_window, true);
  }
}

static void notice_load(Window *window) {
  Layer *root = window_get_root_layer(window);
  GRect bounds = layer_get_bounds(root);
  GRect inset = grect_inset(bounds, GEdgeInsets(PBL_IF_ROUND_ELSE(24, 6), PBL_IF_ROUND_ELSE(18, 6)));
  s_notice_title = text_layer_create(GRect(inset.origin.x, inset.origin.y, inset.size.w, 56));
  text_layer_set_font(s_notice_title, fonts_get_system_font(FONT_KEY_GOTHIC_24_BOLD));
  text_layer_set_text_alignment(s_notice_title, PBL_IF_ROUND_ELSE(GTextAlignmentCenter, GTextAlignmentLeft));
  text_layer_set_background_color(s_notice_title, GColorClear);
  text_layer_set_text(s_notice_title, s_notice_title_text);
  s_notice_body = text_layer_create(GRect(inset.origin.x, inset.origin.y + 56, inset.size.w, inset.size.h - 56));
  text_layer_set_font(s_notice_body, fonts_get_system_font(FONT_KEY_GOTHIC_18));
  text_layer_set_text_alignment(s_notice_body, PBL_IF_ROUND_ELSE(GTextAlignmentCenter, GTextAlignmentLeft));
  text_layer_set_background_color(s_notice_body, GColorClear);
  text_layer_set_overflow_mode(s_notice_body, GTextOverflowModeTrailingEllipsis);
  text_layer_set_text(s_notice_body, s_notice_body_text);
  layer_add_child(root, text_layer_get_layer(s_notice_title));
  layer_add_child(root, text_layer_get_layer(s_notice_body));
}

static void notice_unload(Window *window) {
  text_layer_destroy(s_notice_title);
  text_layer_destroy(s_notice_body);
  if (s_notice_timer) {
    app_timer_cancel(s_notice_timer);
    s_notice_timer = NULL;
  }
}

static void show_notice(const char *title, const char *body) {
  strncpy(s_notice_title_text, title, sizeof(s_notice_title_text) - 1);
  s_notice_title_text[sizeof(s_notice_title_text) - 1] = '\0';
  strncpy(s_notice_body_text, body, sizeof(s_notice_body_text) - 1);
  s_notice_body_text[sizeof(s_notice_body_text) - 1] = '\0';
  if (window_stack_contains_window(s_notice_window)) {
    layer_mark_dirty(window_get_root_layer(s_notice_window));
  } else {
    window_stack_push(s_notice_window, true);
  }
  if (s_notice_timer) {
    app_timer_reschedule(s_notice_timer, 6000);
  } else {
    s_notice_timer = app_timer_register(6000, notice_timeout, NULL);
  }
}

// The actions of an item

static const char *action_name(Action action) {
  switch (action) {
    case ACTION_RUN_NOW: return "Run now";
    case ACTION_MESSAGE: return "Dictate message";
    case ACTION_SNOOZE: return "Snooze 1 hour";
    case ACTION_UNSCHEDULE: return "Unschedule";
    case ACTION_YES: return "Yes (1)";
    case ACTION_YES_ALWAYS: return "Yes, always (2)";
    case ACTION_NO: return "No (Esc)";
    case ACTION_CONTINUE: return "Say \"continue\"";
  }
  return "";
}

static void add_action(Action action) {
  if (s_action_count < MAX_ACTIONS) {
    s_actions[s_action_count++] = action;
  }
}

static void build_actions(const Item *item) {
  s_action_count = 0;
  bool open = item->state == STATE_RUNNING || item->state == STATE_DONE ||
              item->state == STATE_NEEDS_INPUT || item->state == STATE_WORKING;
  if (item->state == STATE_NEEDS_INPUT) {
    add_action(ACTION_YES);
    add_action(ACTION_YES_ALWAYS);
    add_action(ACTION_NO);
  }
  if (open) {
#if defined(PBL_MICROPHONE)
    add_action(ACTION_MESSAGE);
#endif
    add_action(ACTION_CONTINUE);
  }
  if (item->kind == KIND_TASK && item->state != STATE_RUNNING) {
    add_action(ACTION_RUN_NOW);
  }
  if (item->kind == KIND_TASK &&
      (item->state == STATE_SCHEDULED || item->state == STATE_MISSED || item->state == STATE_WAITING_USAGE)) {
    add_action(ACTION_SNOOZE);
    add_action(ACTION_UNSCHEDULE);
  }
}

#if defined(PBL_MICROPHONE)
static void dictation_done(DictationSession *session, DictationSessionStatus status, char *transcription,
                           void *context) {
  if (status == DictationSessionStatusSuccess && transcription && transcription[0]) {
    send_command(CMD_ACTION, &s_selected, ACTION_MESSAGE, transcription);
  }
}
#endif

static uint16_t action_rows(MenuLayer *menu, uint16_t section, void *context) {
  return s_action_count;
}

static void action_draw_row(GContext *ctx, const Layer *cell, MenuIndex *index, void *context) {
  menu_cell_basic_draw(ctx, cell, action_name(s_actions[index->row]), NULL, NULL);
}

// (round screens have no room for a header)
#if defined(PBL_RECT)
static int16_t action_header_height(MenuLayer *menu, uint16_t section, void *context) {
  return MENU_CELL_BASIC_HEADER_HEIGHT;
}

static void action_draw_header(GContext *ctx, const Layer *cell, uint16_t section, void *context) {
  menu_cell_basic_header_draw(ctx, cell, s_selected.title);
}
#endif

static void action_select(MenuLayer *menu, MenuIndex *index, void *context) {
  Action action = s_actions[index->row];
  if (action == ACTION_MESSAGE) {
#if defined(PBL_MICROPHONE)
    dictation_session_start(s_dictation);
#endif
    return;
  }
  send_command(CMD_ACTION, &s_selected, action, NULL);
  window_stack_remove(s_action_window, true);
}

static void action_load(Window *window) {
  Layer *root = window_get_root_layer(window);
  s_action_menu = menu_layer_create(layer_get_bounds(root));
  menu_layer_set_callbacks(s_action_menu, NULL, (MenuLayerCallbacks){
    .get_num_rows = action_rows,
    .draw_row = action_draw_row,
    .get_header_height = PBL_IF_RECT_ELSE(action_header_height, NULL),
    .draw_header = PBL_IF_RECT_ELSE(action_draw_header, NULL),
    .select_click = action_select,
  });
#if defined(PBL_COLOR)
  menu_layer_set_highlight_colors(s_action_menu, GColorIslamicGreen, GColorWhite);
#endif
  menu_layer_set_click_config_onto_window(s_action_menu, window);
  layer_add_child(root, menu_layer_get_layer(s_action_menu));
}

static void action_unload(Window *window) {
  menu_layer_destroy(s_action_menu);
  s_action_menu = NULL;
}

// The list

static const char *state_mark(int state) {
  switch (state) {
    case STATE_NEEDS_INPUT: return "! ";
    case STATE_RUNNING:
    case STATE_WORKING: return "> ";
    case STATE_DONE: return "* ";
    case STATE_MISSED: return "x ";
    default: return "";
  }
}

static uint16_t main_rows(MenuLayer *menu, uint16_t section, void *context) {
  return s_count > 0 ? s_count : 1;
}

static int16_t main_header_height(MenuLayer *menu, uint16_t section, void *context) {
  return s_status[0] ? MENU_CELL_BASIC_HEADER_HEIGHT : 0;
}

static void main_draw_header(GContext *ctx, const Layer *cell, uint16_t section, void *context) {
  menu_cell_basic_header_draw(ctx, cell, s_status);
}

static void main_draw_row(GContext *ctx, const Layer *cell, MenuIndex *index, void *context) {
  if (s_count == 0) {
    menu_cell_basic_draw(ctx, cell, "Nothing here", s_status[0] ? s_status : "No AI tasks", NULL);
    return;
  }
  Item *item = &s_items[index->row];
  char title[TITLE_LENGTH + 4];
  snprintf(title, sizeof(title), "%s%s", state_mark(item->state), item->title);
  menu_cell_basic_draw(ctx, cell, title, item->subtitle, NULL);
}

static void main_select(MenuLayer *menu, MenuIndex *index, void *context) {
  if (s_count == 0 || index->row >= s_count) {
    send_command(CMD_REFRESH, NULL, 0, NULL);
    return;
  }
  s_selected = s_items[index->row];
  build_actions(&s_selected);
  if (s_action_count == 0) {
    show_notice(s_selected.title, s_selected.subtitle);
    return;
  }
  window_stack_push(s_action_window, true);
}

static void main_long_select(MenuLayer *menu, MenuIndex *index, void *context) {
  send_command(CMD_REFRESH, NULL, 0, NULL);
}

static void main_load(Window *window) {
  Layer *root = window_get_root_layer(window);
  s_menu = menu_layer_create(layer_get_bounds(root));
  menu_layer_set_callbacks(s_menu, NULL, (MenuLayerCallbacks){
    .get_num_rows = main_rows,
    .get_header_height = main_header_height,
    .draw_header = main_draw_header,
    .draw_row = main_draw_row,
    .select_click = main_select,
    .select_long_click = main_long_select,
  });
#if defined(PBL_COLOR)
  menu_layer_set_highlight_colors(s_menu, GColorIslamicGreen, GColorWhite);
#endif
  menu_layer_set_click_config_onto_window(s_menu, window);
  layer_add_child(root, menu_layer_get_layer(s_menu));
}

static void main_unload(Window *window) {
  menu_layer_destroy(s_menu);
  s_menu = NULL;
}

static void init(void) {
  s_main_window = window_create();
  window_set_window_handlers(s_main_window, (WindowHandlers){.load = main_load, .unload = main_unload});
  s_action_window = window_create();
  window_set_window_handlers(s_action_window, (WindowHandlers){.load = action_load, .unload = action_unload});
  s_notice_window = window_create();
  window_set_window_handlers(s_notice_window, (WindowHandlers){.load = notice_load, .unload = notice_unload});
#if defined(PBL_MICROPHONE)
  s_dictation = dictation_session_create(256, dictation_done, NULL);
#endif
  app_message_register_inbox_received(inbox_received);
  app_message_open(512, 512);
  window_stack_push(s_main_window, true);
}

static void deinit(void) {
#if defined(PBL_MICROPHONE)
  dictation_session_destroy(s_dictation);
#endif
  window_destroy(s_notice_window);
  window_destroy(s_action_window);
  window_destroy(s_main_window);
}

int main(void) {
  init();
  app_event_loop();
  deinit();
}
