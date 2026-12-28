use super::*;

fn page(html: &str) -> Page {
    super::page(html).expect("a page")
}

fn nodes(html: &str) -> Vec<Node> {
    page(html).nodes
}

/// Every word of a page, a line for each text.
fn words(nodes: &[Node]) -> Vec<String> {
    let mut out = Vec::new();
    for node in nodes {
        match node {
            Node::Text(text) => out.push(text.runs.iter().map(|r| r.text.as_str()).collect()),
            Node::Box(block) => out.extend(words(&block.children)),
            Node::Line(line) => out.extend(words(&line.items)),
            Node::Grid(grid) => grid.cells.iter().for_each(|c| out.extend(words(&c.block.children))),
            Node::Image(_) => {}
        }
    }
    out
}

fn text(node: &Node) -> &Text {
    match node {
        Node::Text(text) => text,
        other => panic!("not words: {other:?}"),
    }
}

fn block(node: &Node) -> &Block {
    match node {
        Node::Box(block) => block,
        other => panic!("not a box: {other:?}"),
    }
}

fn grid(node: &Node) -> &Grid {
    match node {
        Node::Grid(grid) => grid,
        other => panic!("not a grid: {other:?}"),
    }
}

fn picture(node: &Node) -> &Picture {
    match node {
        Node::Image(picture) => picture,
        other => panic!("not a picture: {other:?}"),
    }
}

#[test]
fn plain_words_are_one_text_with_nothing_designed() {
    let page = page("<div>Hello <b>there</b>\n  you</div><div><br></div><div>Bye</div>");
    assert!(!page.designed);
    assert_eq!(words(&page.nodes), ["Hello there you", "\u{a0}", "Bye"]);
    let first = text(&page.nodes[0]);
    assert_eq!(first.runs[1].weight, 700);
    assert_eq!(first.runs[0].weight, 400);
}

#[test]
fn styles_in_the_head_reach_the_words() {
    let nodes = nodes(
        "<head><style>.t { color: #ff0000; font-size: 24px } td.x a { color: green !important }</style></head>\
         <body><p class=t>Red</p><table><tr><td class=x><a href='https://a.example' style='color:blue'>go</a></td></tr></table></body>",
    );
    let red = &text(&block(&nodes[0]).children[0]).runs[0];
    assert_eq!((red.color, red.size), (Some(Rgba { r: 255, g: 0, b: 0, a: 255 }), Some(24.)));
    let link = nodes.iter().flat_map(find_runs).find(|r| r.text == "go").unwrap();
    assert_eq!(link.link.as_deref(), Some("https://a.example"));
    assert_eq!(link.color, Some(Rgba { r: 0, g: 128, b: 0, a: 255 }));
}

fn find_runs(node: &Node) -> Vec<Run> {
    match node {
        Node::Text(text) => text.runs.clone(),
        Node::Box(block) => block.children.iter().flat_map(find_runs).collect(),
        Node::Line(line) => line.items.iter().flat_map(find_runs).collect(),
        Node::Grid(grid) => grid.cells.iter().flat_map(|c| c.block.children.iter().flat_map(find_runs)).collect(),
        Node::Image(_) => Vec::new(),
    }
}

#[test]
fn columns_of_a_table_stand_side_by_side() {
    let nodes = nodes(
        "<table width=600 align=center cellpadding=0 cellspacing=0><tr>\
         <td width=200>One</td><td width=400 bgcolor='#eeeeee'>Two</td></tr></table>",
    );
    let grid = grid(&nodes[0]);
    assert_eq!(grid.frame.width, Length::Px(600.));
    assert_eq!(grid.frame.place, Place::Center);
    assert_eq!(grid.columns, [Track::Share(200.), Track::Share(400.)]);
    assert_eq!(grid.cells[1].column, 1);
    assert_eq!(grid.cells[1].block.frame.background, Some(Rgba { r: 0xee, g: 0xee, b: 0xee, a: 255 }));
}

#[test]
fn a_table_of_one_column_is_boxes_one_under_another() {
    let nodes = nodes(
        "<table width='100%' cellpadding=0 cellspacing=0 bgcolor='#101010'><tr><td style='padding:20px'>A</td></tr><tr><td>B</td></tr></table>",
    );
    let outer = block(&nodes[0]);
    assert_eq!(outer.frame.background, Some(Rgba { r: 16, g: 16, b: 16, a: 255 }));
    assert_eq!(block(&outer.children[0]).frame.padding.left, 20.);
    assert_eq!(words(&nodes), ["A", "B"]);
}

#[test]
fn a_column_only_wide_cells_cover_is_no_column() {
    let nodes = nodes(
        "<table><tr><td colspan=3>Head</td></tr><tr><td colspan=2>Left</td><td>Right</td></tr></table>",
    );
    let grid = grid(&nodes[0]);
    assert_eq!(grid.columns.len(), 2);
    assert_eq!(grid.cells[0].columns, 2);
    assert_eq!((grid.cells[2].row, grid.cells[2].column), (1, 1));
}

#[test]
fn a_cell_over_two_rows_keeps_its_column() {
    let nodes = nodes("<table><tr><td rowspan=2>Tall</td><td>a</td></tr><tr><td>b</td></tr></table>");
    let grid = grid(&nodes[0]);
    assert_eq!(grid.cells[0].rows, 2);
    assert_eq!((grid.cells[2].row, grid.cells[2].column), (1, 1));
}

#[test]
fn a_link_with_a_fill_and_room_is_a_button() {
    let nodes = nodes(
        "<div style='text-align:center'><a href='https://a.example/x' style='display:inline-block;background:#6b4eff;\
         color:#fff;padding:12px 24px;border-radius:6px'>View More</a></div>",
    );
    let button = block(&nodes[0]);
    assert_eq!(button.frame.place, Place::Center);
    assert_eq!(button.frame.link.as_deref(), Some("https://a.example/x"));
    assert_eq!((button.frame.radius, button.frame.padding.left), (6., 24.));
    assert_eq!(words(&nodes), ["View More"]);
}

#[test]
fn a_picture_keeps_its_size_and_link() {
    let page = page(
        "<center><a href='https://a.example'><img src='https://i.example/a.png' width=300 height=100 alt='Hi'></a></center>\
         <img src='https://t.example/open.gif' width=1 height=1>",
    );
    let picture = picture(&page.nodes[0]);
    assert_eq!((picture.width, picture.height), (Length::Px(300.), Some(100.)));
    assert_eq!(picture.place, Place::Center);
    assert_eq!(picture.link.as_deref(), Some("https://a.example"));
    assert_eq!(page.nodes.len(), 1, "the tracker is not drawn");
    assert_eq!(page.remote_images(), ["https://i.example/a.png"]);
}

#[test]
fn a_column_keeps_its_edges_where_it_has_to_be_narrower() {
    let most = |outer: u32, inner: u32| {
        let made = nodes(&format!(
            "<table align=center width={outer} style='background-color:#eee'><tr><td>\
             <table align=center width={inner} style='background-color:#fff'><tr><td>words</td></tr></table></td></tr></table>"
        ));
        block(&block(&block(&made[0]).children[0]).children[0]).frame.max_width
    };
    assert!(matches!(most(600, 480), Length::Percent(share) if (80. ..81.).contains(&share)));
    assert_eq!(most(600, 600), Length::Auto, "there are none");
    assert_eq!(most(600, 200), Length::Auto, "it fits as it is");
}

#[test]
fn hidden_text_is_not_shown() {
    let nodes = nodes(
        "<div style='display:none;max-height:0'>Preview</div><div style='max-height:0;overflow:hidden'>Too</div>\
         <span style='font-size:0'>Zero</span><p>Shown</p>",
    );
    assert_eq!(words(&nodes), ["Shown"]);
}

#[test]
fn margins_that_meet_are_one() {
    let nodes = nodes("<p style='margin:10px 0 20px'>a</p><p style='margin:15px 0 0'>b</p>");
    let (a, b) = (block(&nodes[0]).frame.margin, block(&nodes[1]).frame.margin);
    assert_eq!(a.bottom + b.top, 20.);
}

#[test]
fn floats_share_a_line() {
    let nodes = nodes(
        "<table align=left width=280><tr><td>L</td></tr></table><table align=right width=280><tr><td>R</td></tr></table>",
    );
    let Node::Line(line) = &nodes[0] else { panic!("{nodes:?}") };
    assert_eq!(line.items.len(), 2);
    assert!(line.apart);
}

#[test]
fn a_list_has_its_marks() {
    let nodes = nodes("<ol><li>one</li><li>two</li></ol><ul><li>dot</li></ul>");
    let list = block(&nodes[0]);
    assert_eq!(block(&list.children[1]).marker.as_ref().unwrap().0, "2.");
    assert_eq!(block(&block(&nodes[1]).children[0]).marker.as_ref().unwrap().0, "\u{2022}");
}

#[test]
fn broken_or_hostile_markup_is_still_read() {
    for html in ["<table><tr><td>a<table><tr><td>b", "<b><p>x</b></p>", "</div></td>x", "<a href='javascript:x()'>x</a>"] {
        let page = page(html);
        assert!(!words(&page.nodes).is_empty(), "{html}");
    }
    assert!(find_runs(&nodes("<a href='javascript:x()'>x</a>")[0]).iter().all(|r| r.link.is_none()));
    let deep = "<div style='padding:1px'>".repeat(5000) + "x";
    super::page(&deep);
    let wide = format!("<table><tr>{}</tr></table>", "<td colspan=60000>x</td>".repeat(500));
    super::page(&wide);
}

#[test]
fn a_paragraph_of_a_hard_space_is_an_empty_line() {
    let nodes = nodes("<p style='margin:0'>one</p><p style='margin:0'>&nbsp;</p><p style='margin:0'>two</p>");
    assert_eq!(words(&nodes), ["one", "\u{a0}", "two"]);
}

#[test]
fn a_paragraph_after_another_is_told_apart_from_the_first() {
    let nodes = nodes(
        "<style>p{margin:0} p + p{margin-top:16px} a:link{color:#ff0000;text-decoration:none}</style>\
         <p>one</p><p>two <a href='https://a.example'>go</a></p><div></div><p>three</p>",
    );
    assert_eq!(words(&nodes), ["one", "two go", "three"]);
    assert_eq!(block(&nodes[1]).frame.margin.top, 16.);
    assert!(matches!(&nodes[0], Node::Text(_)));
    assert!(matches!(&nodes[2], Node::Text(_)), "a div is between them");
    let link = find_runs(&nodes[1]).into_iter().find(|r| r.text == "go").unwrap();
    assert_eq!((link.color, link.underline), (Some(Rgba { r: 255, g: 0, b: 0, a: 255 }), false));
}

#[test]
fn a_border_is_told_in_any_order() {
    let border = |style: &str| {
        let nodes = nodes(&format!("<div style='{style}'>x</div>"));
        match &nodes[0] {
            Node::Box(block) => block.frame.borders[0],
            _ => None,
        }
    };
    let grey = Rgba { r: 0xe6, g: 0xe6, b: 0xe6, a: 255 };
    let told = border("border-color:#e6e6e6;border-width:2px;border-style:solid").unwrap();
    assert_eq!((told.width, told.color), (2., grey));
    let top = border("border-top-width:1px;border-top-style:solid;border-top-color:#e6e6e6").unwrap();
    assert_eq!((top.width, top.color), (1., grey));
    // One that is there and cannot be seen.
    let clear = border("border-style:solid;border-width:1px;border-color:transparent").unwrap();
    assert_eq!((clear.width, clear.color.a), (1., 0));
    // A width with no kind is no border.
    assert_eq!(border("border-width:1px;border-color:#e6e6e6;padding:4px"), None);
    assert_eq!(border("border:1px solid red;border-style:none;padding:4px"), None);
}

#[test]
fn a_column_that_wants_it_all_leaves_the_others_their_words() {
    let nodes = nodes("<table width='100%'><tr><td>Device:</td><td style='width:100%'>Edge</td></tr></table>");
    assert_eq!(grid(&nodes[0]).columns, [Track::Auto, Track::Share(100.)]);
}

#[test]
fn a_float_as_wide_as_its_place_is_no_float() {
    let nodes = nodes(
        "<table align=left width='100%' cellpadding=0 cellspacing=0><tr><td style='text-align:center'>\
         <img src='https://i.example/a.png' width=114 alt=Logo></td></tr></table>",
    );
    let picture = match &nodes[0] {
        Node::Line(line) => panic!("floated: {line:?}"),
        node => picture(node),
    };
    assert_eq!(picture.place, Place::Center);
}

#[test]
fn a_mark_inside_its_item_goes_with_the_words() {
    let nodes = nodes("<ul style='padding:0'><li style='list-style-position:inside'>one</li></ul>");
    assert_eq!(words(&nodes), ["\u{2022}\u{a0}\u{a0} one"]);
}

#[test]
fn a_heading_cell_is_centred_unless_the_table_says_where() {
    let align = |html: &str| find_text(&nodes(html)[0]).align;
    assert_eq!(align("<table width=300><tr><th>H</th></tr></table>"), Align::Center);
    assert_eq!(align("<table width=300 style='text-align:left'><tr><th>H</th></tr></table>"), Align::Start);
}

fn find_text(node: &Node) -> Text {
    match node {
        Node::Text(text) => text.clone(),
        Node::Box(block) => find_text(&block.children[0]),
        other => panic!("no words first: {other:?}"),
    }
}

#[test]
fn room_between_the_links_of_a_footer_is_kept() {
    let nodes = nodes("<div><a href='https://a.example'>A</a><span style='margin:0 8px'>|</span><a href='https://b.example'>B</a></div>");
    let all = &words(&nodes)[0];
    assert_eq!(all.replace('\u{a0}', ""), "A|B");
    assert!(all.contains("A\u{a0}\u{a0}|\u{a0}\u{a0}"), "{all:?}");
}

#[test]
fn a_footnote_number_is_raised() {
    assert_eq!(words(&nodes("<p>5 mins<sup>12</sup> and<sup>th</sup></p>")), ["5 mins\u{b9}\u{b2} andth"]);
}

#[test]
fn a_letter_with_no_margin_goes_to_the_edge_unless_its_words_would() {
    let margin = |html: &str| page(html).margin.left;
    assert_eq!(margin("<body style='margin:0'><table width='100%' bgcolor='#eee'><tr><td align=center>\
                       <table width=600><tr><td>Hi</td></tr></table></td></tr></table></body>"), 0.);
    assert_eq!(margin("<body style='margin:0'><p>Hi</p></body>"), 12.);
}

#[test]
fn a_table_in_a_line_of_words_is_still_a_table() {
    let made = nodes(
        "<table width=400 style='display:inline-table'><tr><td width=40>T</td><td>Name</td></tr></table>",
    );
    assert_eq!(grid(&made[0]).columns.len(), 2);
    // Its width worked out, as the makers of columns for phones have it.
    let made = nodes(
        "<table width=600 cellpadding=0 cellspacing=0><tr><td><table bgcolor=black style='display:inline-table;width:100%;\
         width:calc(230400px - 48000%);min-width:calc(100%)'><tr><td>a</td></tr></table></td></tr></table>",
    );
    fn inner(node: &Node) -> Option<&Frame> {
        let Node::Box(b) = node else { return None };
        if b.frame.background.is_some() { Some(&b.frame) } else { b.children.iter().find_map(inner) }
    }
    assert_eq!(inner(&made[0]).expect("the black one").min_width, Length::Percent(100.));
}

#[test]
fn a_table_put_among_the_rows_of_another_comes_after_it() {
    let made = nodes(
        "<table><tr><td>first</td></tr><tr><td>second</td></tr><table><tr><td>last</td></tr></table></table>",
    );
    assert_eq!(words(&made), ["first", "second", "last"]);
}

#[test]
fn an_empty_box_keeps_what_is_around_it_apart() {
    let made = nodes("<p style='margin:10px 0'>a</p><div style='margin:40px'></div><p style='margin:10px 0'>b</p>");
    let apart: f32 = block(&made[0]).frame.margin.bottom + block(&made[1]).frame.margin.top;
    assert_eq!((made.len(), apart), (2, 40.));
    // And a row with no cells in it.
    let made = nodes("<table cellpadding=0 cellspacing=0><tr><td>a</td></tr><tr style='height:18px'></tr><tr><td>b</td></tr></table>");
    assert!(matches!(&block(&made[0]).children[1], Node::Box(b) if b.frame.min_height == 18.), "{made:?}");
}

#[test]
fn a_table_that_is_only_a_line_is_drawn() {
    let made = nodes("<table width='50%' style='border-top:3px solid #eee;font-size:0'><tr><td> &nbsp; </td></tr></table><p>x</p>");
    assert!(block(&made[0]).frame.borders[0].is_some());
}

#[test]
fn a_code_in_a_sentence_does_not_break_it() {
    let made = nodes("<p>Search <code style='background:#eee;padding:2px 6px'>site:a.vn</code> on Google</p>");
    let runs = find_runs(&made[0]);
    assert_eq!(words(&made).len(), 1);
    assert!(runs.iter().any(|r| r.text.contains("site:a.vn") && r.background.is_some()));
}

#[test]
fn a_list_is_marked_as_it_says() {
    fn marks(nodes: &[Node], out: &mut Vec<String>) {
        for node in nodes {
            if let Node::Box(b) = node {
                out.extend(b.marker.as_ref().map(|(mark, _)| mark.clone()));
                marks(&b.children, out);
            }
        }
    }
    let of = |html: &str| {
        let mut out = Vec::new();
        marks(&nodes(html), &mut out);
        out
    };
    assert_eq!(of("<ul style='list-style-type:decimal'><li>a<li>b</ul>"), ["1.", "2."]);
    assert_eq!(of("<ol type=a start=26><li>a<li>b</ol>"), ["z.", "aa."]);
    assert_eq!(of("<ol style='list-style:upper-roman' start=9><li>a</ol>"), ["IX."]);
    assert_eq!(of("<ul><li>a<ul><li>b</ul></ul>"), ["\u{2022}", "\u{25e6}"]);
}

#[test]
fn a_picture_with_no_size_yet_has_the_place_its_tag_gives_it() {
    let made = nodes("<img src='https://a.vn/x.png' width='32px' height='64px' style='width:auto;height:auto' title='X'>");
    let made = picture(&made[0]);
    assert_eq!((made.told, made.alt.as_str()), (Some((32., 64.)), "X"));
}

#[test]
fn a_mark_that_stands_in_for_a_name_is_not_one() {
    let of = |alt: &str| {
        let made = nodes(&format!("<img src='https://a.vn/x.png' width=32 height=64 alt='{alt}'>"));
        picture(&made[0]).alt.clone()
    };
    assert_eq!([of("#"), of(" - "), of(":)"), of("\u{2022}")], ["", "", ":)", "\u{2022}"]);
}

#[test]
fn only_tables_have_a_fill_from_an_attribute() {
    let made = nodes("<div bgcolor='#ff0000'>a</div>");
    assert!(matches!(made[0], Node::Text(_)), "{made:?}");
}

#[test]
fn margins_in_a_cell_stay_in_it() {
    let cell = |words: &str| format!("<table width='100%' cellpadding=0 cellspacing=0><tr><td><div style='margin:12px 0'>{words}</div></td></tr></table>");
    let made = nodes(&(cell("a") + &cell("b")));
    let down: f32 = made.iter().map(|n| {
        fn all(node: &Node) -> f32 {
            let Node::Box(b) = node else { return 0. };
            b.frame.margin.down() + b.frame.padding.down() + b.children.iter().map(all).sum::<f32>()
        }
        all(n)
    }).sum();
    assert_eq!(down, 48., "{made:?}");
}

#[test]
fn icons_with_room_between_them_keep_it() {
    let icon = "<a href='https://a.vn' style='margin-right:10px'><img src='https://a.vn/i.png' height=30></a>";
    let made = nodes(&format!("<p>{icon}{icon}</p>"));
    let Node::Line(line) = &block(&made[0]).children[0] else { panic!("{made:?}") };
    assert!(line.items.iter().any(|n| matches!(n, Node::Text(t) if t.runs[0].text.contains('\u{a0}'))));
}

#[test]
fn words_that_are_to_stay_on_one_line_do() {
    let made = nodes("<p><span style='white-space:nowrap'>By Martin Peers</span> </p>");
    assert!(text(&block(&made[0]).children[0]).no_wrap);
    let made = nodes("<p><span style='white-space:nowrap'>a b</span> and more</p>");
    assert!(!text(&block(&made[0]).children[0]).no_wrap);
}

#[test]
fn columns_made_of_table_cells_stand_side_by_side() {
    let made = nodes("<div><div style='display:table-cell;width:150px'>a</div><div style='display:table-cell;width:150px'>b</div></div>");
    let Node::Line(line) = &made[0] else { panic!("{made:?}") };
    assert_eq!((line.items.len(), line.down), (2, Align::Start));
}

#[test]
fn a_table_grows_to_a_wider_one_in_it() {
    let made = nodes("<table width=135 cellpadding=0 cellspacing=0><tr><td><table width=250><tr><td>a</td><td>b</td></tr></table></td></tr></table>");
    assert_eq!(block(&made[0]).frame.width, Length::Px(250.));
}

#[test]
fn icons_stand_a_space_or_a_gap_apart() {
    let icon = "<img src='https://a.vn/i.png' width=30 height=30>";
    let made = nodes(&format!("<div>{icon} {icon}</div>"));
    let Node::Line(line) = &made[0] else { panic!("{made:?}") };
    assert_eq!(line.items.len(), 3);
    let made = nodes(&format!("<div style='display:flex;gap:4px 24px'>{icon}{icon}</div>"));
    let Node::Line(line) = &made[0] else { panic!("{made:?}") };
    assert_eq!((line.items.len(), line.gap), (2, 24.));
}

#[test]
fn words_go_beside_a_picture_that_floats_whatever_its_size() {
    let made = nodes("<div><div style='float:right'><img src='https://a.vn/i.png' style='max-width:200px'></div><p>Words</p></div>");
    let Node::Line(line) = &made[0] else { panic!("{made:?}") };
    assert_eq!((made.len(), line.items.len(), line.wrap), (1, 2, false));
    assert!(matches!(&line.items[0], Node::Box(b) if matches!(b.children[0], Node::Text(_) | Node::Box(_))), "{line:?}");
}

#[test]
fn cells_can_be_further_apart_across_than_down() {
    let made = nodes("<table style='border-spacing:24px 12px' bgcolor=yellow><tr><td style='padding:0'>Go</td></tr></table>");
    let p = block(&made[0]).frame.padding;
    assert_eq!((p.left, p.top), (24., 12.));
}
