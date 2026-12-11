fn main() {
    println!("LayoutBox {}", std::mem::size_of::<nirvana_layout::box_type::LayoutBox>());
    println!("ComputedValues {}", std::mem::size_of::<nirvana_style::values::ComputedValues>());
    println!("TextRun {}", std::mem::size_of::<nirvana_layout::box_type::TextRun>());
    println!("DisplayCommand {}", std::mem::size_of::<nirvana_gfx::display_list::DisplayCommand>());
    println!("DomNode {}", std::mem::size_of::<nirvana_dom::Node>());
}
